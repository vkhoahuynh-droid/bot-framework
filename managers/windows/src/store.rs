//! Installed bot versions: `<data_dir>/store/<bot>/versions/<version>/` plus `state.json`.
//!
//! A version is downloaded into `staging/`, every file is checked against the manifest's size
//! and SHA-256, and only then is the folder renamed into `versions/` and `state.json` switched
//! (written to `.tmp`, synced, renamed). Each channel keeps `current` and `previous`, and the
//! previous version stays on disk for rollback.

use crate::collect::RunRecord;
use crate::config::{BotConfig, Channel, HealthCheckConfig};
use crate::manifest::{Manifest, Version, MANIFEST_FILE};
use crate::release::{select_release, ReleaseSource};
use crate::util::{now_ms, sha256_file, sha256_hex, write_atomic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const MAX_MANIFEST_BYTES: u64 = 1 << 20;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BotState {
    pub bot: String,
    /// Keyed by channel name (`stable`, `beta`).
    pub channels: BTreeMap<String, ChannelState>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelState {
    pub current: Option<String>,
    pub previous: Option<String>,
    /// Release tag of `current` (informational).
    #[serde(default)]
    pub tag: Option<String>,
    pub updated_ts: u64,
    /// Health gate of `current`. A newly installed version starts `pending`.
    #[serde(default)]
    pub health: Health,
    /// Versions that were rolled back automatically; `sync` does not install them again.
    #[serde(default)]
    pub quarantined: Vec<QuarantinedVersion>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Health {
    #[default]
    Healthy,
    Pending {
        consecutive_ok: u32,
        consecutive_fail: u32,
        installed_ts: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuarantinedVersion {
    pub version: String,
    pub reason: String,
    pub ts: u64,
}

/// How one finished run counts toward the health gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    Fail(String),
    /// Says nothing about the bot version (device unplugged, cancelled, game not supported...).
    Neutral,
}

/// Classifies a run for the health gate.
///
/// - Protocol violations always fail (they are bot bugs), except on a spawn error.
/// - `timeout` fails only when the run was unproductive (a stall, or the wall limit with no
///   level done). A bot that played levels until `max_run_secs` is healthy.
/// - Outcomes in `rollback_on_outcomes` fail, `ok` passes, everything else is neutral.
pub fn verdict(cfg: &HealthCheckConfig, rec: &RunRecord) -> Verdict {
    if !rec.protocol_warnings.is_empty() && rec.outcome != "spawn_error" {
        return Verdict::Fail(format!(
            "protocol violations: {}",
            rec.protocol_warnings.join("; ")
        ));
    }
    let listed = cfg.rollback_on_outcomes.contains(&rec.outcome);
    if rec.outcome == "timeout" {
        let productive = rec.timeout.as_deref() == Some("wall") && rec.levels_done > 0;
        return match (productive, listed) {
            (true, _) => Verdict::Ok,
            (false, true) => Verdict::Fail(format!(
                "timeout ({})",
                rec.timeout.as_deref().unwrap_or("?")
            )),
            (false, false) => Verdict::Neutral,
        };
    }
    if listed {
        return Verdict::Fail(format!("outcome {}", rec.outcome));
    }
    if rec.outcome == "ok" {
        Verdict::Ok
    } else {
        Verdict::Neutral
    }
}

/// What a run did to the health gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthEvent {
    /// Not counted: gate off, version no longer current, already healthy, or a neutral run.
    NotTracked,
    Counted {
        consecutive_ok: u32,
        consecutive_fail: u32,
    },
    Promoted,
    RolledBack {
        from: String,
        to: String,
    },
    /// The failure limit was reached but there is nothing (valid) to roll back to.
    CannotRollBack(String),
}

/// A verified installed version, ready to run.
#[derive(Debug, Clone)]
pub struct Installed {
    pub version: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Keyed by Windows platform (`windows-adb`, `windows-ios`): only the ones this release
    /// has a build for.
    pub platforms: BTreeMap<String, PlatformInstall>,
}

/// One platform's verified executable and assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformInstall {
    pub exe: PathBuf,
    /// `(flag, absolute path)` for each asset that lists this platform.
    pub assets: Vec<(String, PathBuf)>,
}

impl Installed {
    pub fn for_platform(&self, platform: &str) -> Option<&PlatformInstall> {
        self.platforms.get(platform)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    NoRelease,
    UpToDate(String),
    Installed {
        version: String,
        previous: Option<String>,
    },
    /// The newest release was rolled back automatically before; it is not installed again.
    Quarantined(String),
}

pub struct Store {
    root: PathBuf,
    manager_version: String,
    health: HealthCheckConfig,
    /// Serializes read-modify-write of `state.json` (runs on several devices finish at once).
    lock: Mutex<()>,
}

impl Store {
    pub fn new(data_dir: &Path, manager_version: &str) -> Self {
        Store {
            root: data_dir.join("store"),
            manager_version: manager_version.to_string(),
            health: HealthCheckConfig::default(),
            lock: Mutex::new(()),
        }
    }

    pub fn with_health_check(mut self, health: HealthCheckConfig) -> Self {
        self.health = health;
        self
    }

    fn guard(&self) -> Result<MutexGuard<'_, ()>, String> {
        self.lock
            .lock()
            .map_err(|_| "store lock poisoned".to_string())
    }

    pub fn bot_dir(&self, bot: &str) -> PathBuf {
        self.root.join(bot)
    }

    fn version_dir(&self, bot: &str, version: &str) -> PathBuf {
        self.bot_dir(bot).join("versions").join(version)
    }

    fn state_path(&self, bot: &str) -> PathBuf {
        self.bot_dir(bot).join("state.json")
    }

    pub fn load_state(&self, bot: &str) -> BotState {
        fs::read(self.state_path(bot))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| BotState {
                bot: bot.to_string(),
                ..BotState::default()
            })
    }

    fn save_state(&self, bot: &str, state: &BotState) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
        write_atomic(&self.state_path(bot), &json)
            .map_err(|e| format!("cannot write {}: {e}", self.state_path(bot).display()))
    }

    /// Reads and checks an installed version: manifest valid, every Windows file present with
    /// the right size and SHA-256.
    pub fn verify_version(&self, bot: &str, version: &str) -> Result<Installed, String> {
        if crate::manifest::Version::parse(version).is_none() {
            return Err(format!("{version:?} is not a version"));
        }
        let dir = self.version_dir(bot, version);
        let bytes = fs::read(dir.join(MANIFEST_FILE))
            .map_err(|e| format!("{bot} {version}: no {MANIFEST_FILE}: {e}"))?;
        let manifest = Manifest::parse(&bytes)?;
        manifest
            .validate(&self.manager_version)
            .map_err(|e| format!("{bot} {version}: {}", e.join("; ")))?;
        if manifest.name != bot || manifest.version != version {
            return Err(format!(
                "{bot} {version}: manifest says {} {}",
                manifest.name, manifest.version
            ));
        }
        for f in manifest.manager_files() {
            check_file(&dir.join(&f.file), f.size, &f.sha256)
                .map_err(|e| format!("{bot} {version}: {e}"))?;
        }
        let mut platforms = BTreeMap::new();
        for platform in manifest.windows_platforms() {
            let mut exe = None;
            let mut assets = Vec::new();
            for f in manifest.files_for_platform(platform) {
                let path = dir.join(&f.file);
                match f.arg {
                    None => exe = Some(path),
                    Some(arg) => assets.push((arg, path)),
                }
            }
            let exe = exe.ok_or_else(|| format!("{bot} {version}: no {platform} executable"))?;
            platforms.insert(platform.to_string(), PlatformInstall { exe, assets });
        }
        if platforms.is_empty() {
            return Err(format!(
                "{bot} {version}: no windows-adb or windows-ios build"
            ));
        }
        Ok(Installed {
            version: version.to_string(),
            dir,
            manifest,
            platforms,
        })
    }

    /// The verified `current` version of a channel.
    pub fn installed(&self, bot: &str, channel: Channel) -> Result<Installed, String> {
        let state = self.load_state(bot);
        let current = state
            .channels
            .get(channel.as_str())
            .and_then(|c| c.current.clone())
            .ok_or_else(|| {
                format!(
                    "{bot} has no installed {} version (run sync)",
                    channel.as_str()
                )
            })?;
        self.verify_version(bot, &current)
    }

    /// Installs the newest release of `channel` if it is not already current.
    pub fn sync(
        &self,
        bot: &BotConfig,
        channel: Channel,
        source: &dyn ReleaseSource,
    ) -> Result<SyncOutcome, String> {
        let releases = source.list_releases(&bot.repo)?;
        let Some(release) = select_release(&releases, channel) else {
            return Ok(SyncOutcome::NoRelease);
        };
        let manifest_asset = release
            .asset(MANIFEST_FILE)
            .ok_or("release has no bot.json")?;
        let mut manifest_bytes = Vec::new();
        source.download(
            &bot.repo,
            manifest_asset,
            &mut manifest_bytes,
            MAX_MANIFEST_BYTES,
        )?;
        let manifest = Manifest::parse(&manifest_bytes)
            .map_err(|e| format!("{} {}: {e}", bot.name, release.tag_name))?;
        manifest
            .validate(&self.manager_version)
            .map_err(|e| format!("{} {}: {}", bot.name, release.tag_name, e.join("; ")))?;
        if manifest.name != bot.name {
            return Err(format!(
                "{} {}: manifest is for bot {:?}",
                bot.name, release.tag_name, manifest.name
            ));
        }
        let version = manifest.version.clone();
        let state = self.load_state(&bot.name);
        let ch_state = state.channels.get(channel.as_str());
        let current = ch_state.and_then(|c| c.current.clone());
        if current.as_deref() == Some(version.as_str())
            && self.verify_version(&bot.name, &version).is_ok()
        {
            return Ok(SyncOutcome::UpToDate(version));
        }
        if ch_state.is_some_and(|c| c.quarantined.iter().any(|q| q.version == version)) {
            return Ok(SyncOutcome::Quarantined(version));
        }

        let target = self.version_dir(&bot.name, &version);
        let already_good = target.is_dir()
            && self.verify_version(&bot.name, &version).is_ok_and(|i| {
                sha256_file(&i.dir.join(MANIFEST_FILE)).ok() == Some(sha256_hex(&manifest_bytes))
            });
        if !already_good {
            self.download_version(bot, release, &manifest, &manifest_bytes, source, &target)?;
        }
        let previous = self.activate(&bot.name, channel, &version, Some(&release.tag_name))?;
        self.gc(&bot.name);
        Ok(SyncOutcome::Installed { version, previous })
    }

    fn download_version(
        &self,
        bot: &BotConfig,
        release: &crate::release::Release,
        manifest: &Manifest,
        manifest_bytes: &[u8],
        source: &dyn ReleaseSource,
        target: &Path,
    ) -> Result<(), String> {
        let staging_root = self.bot_dir(&bot.name).join("staging");
        let _ = fs::remove_dir_all(&staging_root); // leftovers of an interrupted sync
        let staging = staging_root.join(format!("{}-{}", manifest.version, now_ms()));
        fs::create_dir_all(&staging)
            .map_err(|e| format!("cannot create {}: {e}", staging.display()))?;
        let result = (|| -> Result<(), String> {
            for f in manifest.manager_files() {
                let asset = release.asset(&f.file).ok_or_else(|| {
                    format!(
                        "{}: {} is not attached to {}",
                        f.label, f.file, release.tag_name
                    )
                })?;
                if asset.size != f.size {
                    return Err(format!(
                        "{}: release asset is {} bytes, manifest says {}",
                        f.file, asset.size, f.size
                    ));
                }
                let path = staging.join(&f.file);
                let mut file =
                    fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                source.download(&bot.repo, asset, &mut file, f.size)?;
                file.flush()
                    .and_then(|_| file.sync_all())
                    .map_err(|e| e.to_string())?;
                drop(file);
                check_file(&path, f.size, &f.sha256)?;
            }
            write_atomic(&staging.join(MANIFEST_FILE), manifest_bytes)
                .map_err(|e| e.to_string())?;
            if target.exists() {
                fs::remove_dir_all(target)
                    .map_err(|e| format!("cannot replace broken {}: {e}", target.display()))?;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::rename(&staging, target)
                .map_err(|e| format!("cannot move into {}: {e}", target.display()))?;
            self.verify_version(&bot.name, &manifest.version)
                .map(|_| ())
        })();
        let _ = fs::remove_dir_all(&staging_root);
        if result.is_err()
            && target.exists()
            && self.verify_version(&bot.name, &manifest.version).is_err()
        {
            let _ = fs::remove_dir_all(target);
        }
        result
    }

    /// Makes `version` current for `channel`; the old current becomes previous. Returns it.
    fn activate(
        &self,
        bot: &str,
        channel: Channel,
        version: &str,
        tag: Option<&str>,
    ) -> Result<Option<String>, String> {
        let _g = self.guard()?;
        let mut state = self.load_state(bot);
        state.bot = bot.to_string();
        let ch = state
            .channels
            .entry(channel.as_str().to_string())
            .or_default();
        let old = ch.current.clone();
        if old.as_deref() != Some(version) {
            ch.previous = old.clone();
            ch.current = Some(version.to_string());
            ch.health = if self.health.enabled {
                Health::Pending {
                    consecutive_ok: 0,
                    consecutive_fail: 0,
                    installed_ts: now_ms(),
                }
            } else {
                Health::Healthy
            };
            // Quarantine entries older than the new version can no longer be selected.
            if let Some(new) = Version::parse(version) {
                ch.quarantined
                    .retain(|q| Version::parse(&q.version).is_none_or(|v| v >= new));
            }
        }
        ch.tag = tag.map(str::to_string);
        ch.updated_ts = now_ms();
        self.save_state(bot, &state)?;
        Ok(old.filter(|o| o != version))
    }

    /// Swaps `current` and `previous` in memory after re-verifying the previous version.
    fn swap_to_previous(
        &self,
        bot: &str,
        channel: Channel,
        ch: &mut ChannelState,
    ) -> Result<(String, String), String> {
        let previous = ch
            .previous
            .clone()
            .ok_or_else(|| format!("{bot} {} has no previous version", channel.as_str()))?;
        self.verify_version(bot, &previous)
            .map_err(|e| format!("cannot roll back: {e}"))?;
        let current = ch.current.clone().unwrap_or_default();
        ch.current = Some(previous.clone());
        ch.previous = Some(current.clone()).filter(|c| !c.is_empty());
        ch.tag = None;
        ch.updated_ts = now_ms();
        // The version rolled back to ran before; it is not put through the gate again.
        ch.health = Health::Healthy;
        Ok((current, previous))
    }

    /// Swaps `current` and `previous` of a channel after re-verifying the previous version.
    pub fn rollback(&self, bot: &str, channel: Channel) -> Result<(String, String), String> {
        let _g = self.guard()?;
        let mut state = self.load_state(bot);
        let ch = state
            .channels
            .get_mut(channel.as_str())
            .ok_or_else(|| format!("{bot} has no {} install", channel.as_str()))?;
        let swapped = self.swap_to_previous(bot, channel, ch)?;
        self.save_state(bot, &state)?;
        Ok(swapped)
    }

    /// Counts a finished run of `version` toward the channel's health gate. On the failure
    /// limit it rolls back to `previous` and quarantines the failed version.
    pub fn record_run(
        &self,
        bot: &str,
        channel: Channel,
        version: &str,
        verdict: &Verdict,
    ) -> Result<HealthEvent, String> {
        if !self.health.enabled || *verdict == Verdict::Neutral {
            return Ok(HealthEvent::NotTracked);
        }
        let _g = self.guard()?;
        let mut state = self.load_state(bot);
        let Some(ch) = state.channels.get_mut(channel.as_str()) else {
            return Ok(HealthEvent::NotTracked);
        };
        let Health::Pending {
            consecutive_ok,
            consecutive_fail,
            installed_ts,
        } = ch.health.clone()
        else {
            return Ok(HealthEvent::NotTracked);
        };
        if ch.current.as_deref() != Some(version) {
            return Ok(HealthEvent::NotTracked);
        }
        let (ok, fail) = match verdict {
            Verdict::Ok => (consecutive_ok + 1, 0),
            _ => (0, consecutive_fail + 1),
        };
        let event = if ok >= self.health.min_success_runs {
            ch.health = Health::Healthy;
            HealthEvent::Promoted
        } else if fail >= self.health.max_failures_before_rollback {
            let reason = match verdict {
                Verdict::Fail(r) => format!("{fail} consecutive failed runs, last: {r}"),
                _ => String::new(),
            };
            let mut trial = ch.clone();
            match self.swap_to_previous(bot, channel, &mut trial) {
                Ok((from, to)) => {
                    trial.quarantined.retain(|q| q.version != from);
                    trial.quarantined.push(QuarantinedVersion {
                        version: from.clone(),
                        reason,
                        ts: now_ms(),
                    });
                    *ch = trial;
                    HealthEvent::RolledBack { from, to }
                }
                Err(e) => {
                    ch.health = Health::Pending {
                        consecutive_ok: ok,
                        consecutive_fail: fail,
                        installed_ts,
                    };
                    HealthEvent::CannotRollBack(e)
                }
            }
        } else {
            ch.health = Health::Pending {
                consecutive_ok: ok,
                consecutive_fail: fail,
                installed_ts,
            };
            HealthEvent::Counted {
                consecutive_ok: ok,
                consecutive_fail: fail,
            }
        };
        self.save_state(bot, &state)?;
        Ok(event)
    }

    /// Clears quarantine for one version, or for all versions of the channel. Returns the
    /// versions removed.
    pub fn unquarantine(
        &self,
        bot: &str,
        channel: Channel,
        version: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let _g = self.guard()?;
        let mut state = self.load_state(bot);
        let Some(ch) = state.channels.get_mut(channel.as_str()) else {
            return Ok(Vec::new());
        };
        let mut removed = Vec::new();
        ch.quarantined.retain(|q| {
            let hit = version.is_none_or(|v| v == q.version);
            if hit {
                removed.push(q.version.clone());
            }
            !hit
        });
        if !removed.is_empty() {
            self.save_state(bot, &state)?;
        }
        Ok(removed)
    }

    /// Removes versions no channel references. A version still running cannot be deleted on
    /// Windows; that is fine, the next sync retries.
    pub fn gc(&self, bot: &str) {
        let state = self.load_state(bot);
        let keep: Vec<&String> = state
            .channels
            .values()
            .flat_map(|c| c.current.iter().chain(c.previous.iter()))
            .collect();
        let Ok(entries) = fs::read_dir(self.bot_dir(bot).join("versions")) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !keep.iter().any(|k| **k == name) {
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }

    pub fn versions_on_disk(&self, bot: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.bot_dir(bot).join("versions"))
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }
}

fn check_file(path: &Path, size: u64, sha256: &str) -> Result<(), String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let meta = fs::metadata(path).map_err(|_| format!("{name} is missing"))?;
    if meta.len() != size {
        return Err(format!(
            "{name} is {} bytes, manifest says {size}",
            meta.len()
        ));
    }
    let actual = sha256_file(path).map_err(|e| format!("{name}: {e}"))?;
    if actual != sha256 {
        return Err(format!(
            "{name} SHA-256 {actual} does not match the manifest"
        ));
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::release::fake::FakeSource;
    use crate::util::testutil::TempDir;

    pub fn bot_config(name: &str) -> BotConfig {
        crate::config::Config::parse(&format!(
            r#"{{"bots":[{{"name":"{name}","repo":"o/{name}"}}]}}"#
        ))
        .expect("cfg")
        .bots
        .remove(0)
    }

    /// Release files for a fake bot version: (bot.json bytes, [(file, bytes)]).
    pub fn release_files(name: &str, version: &str, exe_body: &[u8]) -> Vec<(String, Vec<u8>)> {
        let exe = format!("{name}-{version}-windows-x86_64.exe");
        let jar = format!("{name}-inject-{version}.jar");
        let jar_body = format!("jar {version}").into_bytes();
        let manifest = serde_json::json!({
            "schema": 1, "name": name, "version": version, "protocol": 1,
            "minManagerVersion": "0.1.0", "package": "com.example.game",
            "versionCodes": [300871], "root": "optional",
            "platforms": {
                "windows-adb": {"file": exe, "sha256": sha256_hex(exe_body), "size": exe_body.len(), "arch": "x86_64"},
                "android-local": {"file": format!("{name}-{version}-android-aarch64"), "sha256": "a".repeat(64), "size": 9, "arch": "aarch64", "shells": ["su"]}
            },
            "assets": [{"name": "injector", "file": jar, "sha256": sha256_hex(&jar_body), "size": jar_body.len(),
                        "platforms": ["windows-adb", "android-local"], "arg": "--injector-jar"}]
        });
        vec![
            (
                "bot.json".into(),
                serde_json::to_vec_pretty(&manifest).expect("json"),
            ),
            (exe, exe_body.to_vec()),
            (jar, jar_body),
            // The Android binary is attached but never downloaded by the Windows manager.
            (format!("{name}-{version}-android-aarch64"), b"elf".to_vec()),
        ]
    }

    /// Release files for a `windows-ios` bot: iOS-only, or (`dual`) also `windows-adb` with a
    /// shared asset that lists both platforms.
    pub fn ios_release_files(
        name: &str,
        version: &str,
        exe_body: &[u8],
        dual: bool,
    ) -> Vec<(String, Vec<u8>)> {
        let ios_exe = format!("{name}-{version}-windows-ios-x86_64.exe");
        let data = format!("{name}-data-{version}.bin");
        let data_body = format!("data {version}").into_bytes();
        let mut manifest = serde_json::json!({
            "schema": 1, "name": name, "version": version, "protocol": 1,
            "minManagerVersion": "0.1.0", "root": "unused",
            "ios": {"bundleId": "com.example.game", "bundleVersions": ["412"]},
            "platforms": {
                "windows-ios": {"file": ios_exe, "sha256": sha256_hex(exe_body), "size": exe_body.len(), "arch": "x86_64"}
            },
            "assets": [{"name": "levels", "file": data, "sha256": sha256_hex(&data_body), "size": data_body.len(),
                        "platforms": ["windows-ios"], "arg": "--level-data"}]
        });
        let mut files = vec![(ios_exe, exe_body.to_vec()), (data, data_body)];
        if dual {
            let adb_exe = format!("{name}-{version}-windows-x86_64.exe");
            let adb_body = format!("adb exe {version}").into_bytes();
            manifest["package"] = "com.example.game".into();
            manifest["versionCodes"] = serde_json::json!([300871]);
            manifest["platforms"]["windows-adb"] = serde_json::json!({
                "file": adb_exe, "sha256": sha256_hex(&adb_body), "size": adb_body.len(), "arch": "x86_64"});
            manifest["assets"][0]["platforms"] = serde_json::json!(["windows-adb", "windows-ios"]);
            files.push((adb_exe, adb_body));
        }
        files.insert(
            0,
            (
                "bot.json".into(),
                serde_json::to_vec_pretty(&manifest).expect("json"),
            ),
        );
        files
    }

    pub fn publish_ios(src: &FakeSource, name: &str, version: &str, dual: bool, published: &str) {
        let files = ios_release_files(name, version, format!("ios exe {version}").as_bytes(), dual);
        let refs: Vec<(&str, Vec<u8>)> =
            files.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
        src.add(&format!("v{version}"), false, published, &refs);
    }

    #[test]
    fn ios_only_releases_install_switch_and_roll_back() {
        let t = TempDir::new("store-ios");
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("tiles");
        publish_ios(&src, "tiles", "1.0.0", false, "2026-12-01T00:00:00Z");
        assert!(matches!(
            store.sync(&bot, Channel::Stable, &src),
            Ok(SyncOutcome::Installed { .. })
        ));
        let inst = store
            .installed("tiles", Channel::Stable)
            .expect("installed");
        assert!(inst.for_platform("windows-adb").is_none());
        let ios = inst.for_platform("windows-ios").expect("ios build");
        assert!(ios.exe.ends_with("tiles-1.0.0-windows-ios-x86_64.exe"));
        assert_eq!(ios.assets.len(), 1);
        assert_eq!(ios.assets[0].0, "--level-data");
        assert_eq!(inst.manifest.package, None);

        publish_ios(&src, "tiles", "1.1.0", false, "2026-12-02T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("1.1.0");
        assert_eq!(
            store.rollback("tiles", Channel::Stable),
            Ok(("1.1.0".into(), "1.0.0".into()))
        );
        // A tampered iOS exe makes the version unusable (and blocks rolling back to it).
        let exe = store
            .version_dir("tiles", "1.1.0")
            .join("tiles-1.1.0-windows-ios-x86_64.exe");
        fs::write(&exe, b"ios exe 1.1.X").expect("tamper");
        assert!(store
            .rollback("tiles", Channel::Stable)
            .expect_err("tampered")
            .contains("SHA-256"));
        assert_eq!(
            store
                .installed("tiles", Channel::Stable)
                .expect("cur")
                .version,
            "1.0.0"
        );
    }

    #[test]
    fn dual_platform_releases_install_both_builds_and_share_assets() {
        let t = TempDir::new("store-dual");
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("tiles");
        publish_ios(&src, "tiles", "2.0.0", true, "2026-12-01T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("sync");
        let downloaded = src.downloads.lock().expect("lock").clone();
        assert_eq!(
            downloaded
                .iter()
                .filter(|d| d.starts_with("tiles-data"))
                .count(),
            1,
            "a shared asset is downloaded once: {downloaded:?}"
        );
        let inst = store
            .installed("tiles", Channel::Stable)
            .expect("installed");
        let adb = inst.for_platform("windows-adb").expect("adb");
        let ios = inst.for_platform("windows-ios").expect("ios");
        assert!(adb.exe.ends_with("tiles-2.0.0-windows-x86_64.exe"));
        assert!(ios.exe.ends_with("tiles-2.0.0-windows-ios-x86_64.exe"));
        assert_eq!(adb.assets, ios.assets);
        // Deleting the iOS exe breaks the whole version (both builds are verified).
        fs::remove_file(&ios.exe).expect("rm");
        assert!(store
            .installed("tiles", Channel::Stable)
            .expect_err("missing")
            .contains("missing"));
        // sync repairs it.
        assert!(matches!(
            store.sync(&bot, Channel::Stable, &src),
            Ok(SyncOutcome::Installed { .. })
        ));
        assert!(store.installed("tiles", Channel::Stable).is_ok());
    }

    pub fn publish(src: &FakeSource, name: &str, version: &str, pre: bool, published: &str) {
        let files = release_files(name, version, format!("exe {version}").as_bytes());
        let refs: Vec<(&str, Vec<u8>)> =
            files.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
        src.add(&format!("v{version}"), pre, published, &refs);
    }

    #[test]
    fn sync_installs_verifies_and_switches_atomically() {
        let t = TempDir::new("store");
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("fillwords");
        assert_eq!(
            store.sync(&bot, Channel::Stable, &src),
            Ok(SyncOutcome::NoRelease)
        );

        publish(
            &src,
            "fillwords",
            "0.2.0-beta.1",
            true,
            "2026-12-06T00:00:00Z",
        );
        assert_eq!(
            store.sync(&bot, Channel::Stable, &src),
            Ok(SyncOutcome::NoRelease)
        );
        assert_eq!(
            store.sync(&bot, Channel::Beta, &src),
            Ok(SyncOutcome::Installed {
                version: "0.2.0-beta.1".into(),
                previous: None
            })
        );
        let installed = store
            .installed("fillwords", Channel::Beta)
            .expect("installed");
        assert_eq!(
            installed.platforms.keys().collect::<Vec<_>>(),
            vec!["windows-adb"]
        );
        let inst = installed.for_platform("windows-adb").expect("adb build");
        assert_eq!(
            inst.exe.file_name().and_then(|n| n.to_str()),
            Some("fillwords-0.2.0-beta.1-windows-x86_64.exe")
        );
        assert_eq!(inst.assets.len(), 1);
        assert_eq!(inst.assets[0].0, "--injector-jar");
        assert!(inst.assets[0].1.is_absolute() || inst.assets[0].1.starts_with(t.path()));
        let downloaded = src.downloads.lock().expect("lock").clone();
        assert!(
            !downloaded.iter().any(|d| d.contains("android")),
            "{downloaded:?}"
        );
        assert!(!store.bot_dir("fillwords").join("staging").exists());

        // Same release again: nothing downloaded except bot.json.
        src.downloads.lock().expect("lock").clear();
        assert_eq!(
            store.sync(&bot, Channel::Beta, &src),
            Ok(SyncOutcome::UpToDate("0.2.0-beta.1".into()))
        );
        assert_eq!(
            src.downloads.lock().expect("lock").clone(),
            vec!["bot.json".to_string()]
        );

        publish(
            &src,
            "fillwords",
            "0.2.0-beta.2",
            true,
            "2026-12-07T00:00:00Z",
        );
        assert_eq!(
            store.sync(&bot, Channel::Beta, &src),
            Ok(SyncOutcome::Installed {
                version: "0.2.0-beta.2".into(),
                previous: Some("0.2.0-beta.1".into())
            })
        );
        let state = store.load_state("fillwords");
        let beta = &state.channels["beta"];
        assert_eq!(beta.current.as_deref(), Some("0.2.0-beta.2"));
        assert_eq!(beta.previous.as_deref(), Some("0.2.0-beta.1"));
        assert_eq!(beta.tag.as_deref(), Some("v0.2.0-beta.2"));
        assert!(!store
            .state_path("fillwords")
            .with_file_name("state.json.tmp")
            .exists());

        // A third version: the oldest is garbage-collected, current and previous stay.
        publish(
            &src,
            "fillwords",
            "0.2.0-beta.3",
            true,
            "2026-12-08T00:00:00Z",
        );
        store.sync(&bot, Channel::Beta, &src).expect("sync 3");
        assert_eq!(
            store.versions_on_disk("fillwords"),
            vec!["0.2.0-beta.2", "0.2.0-beta.3"]
        );
    }

    #[test]
    fn rollback_swaps_and_reverifies_previous() {
        let t = TempDir::new("rollback");
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("fillwords");
        assert!(store.rollback("fillwords", Channel::Stable).is_err());
        publish(&src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("1.0.0");
        assert!(store
            .rollback("fillwords", Channel::Stable)
            .expect_err("no previous")
            .contains("no previous"));
        publish(&src, "fillwords", "1.1.0", false, "2026-12-02T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("1.1.0");

        assert_eq!(
            store.rollback("fillwords", Channel::Stable),
            Ok(("1.1.0".into(), "1.0.0".into()))
        );
        assert_eq!(
            store
                .installed("fillwords", Channel::Stable)
                .expect("cur")
                .version,
            "1.0.0"
        );
        // Rolling back again rolls forward.
        assert_eq!(
            store.rollback("fillwords", Channel::Stable),
            Ok(("1.0.0".into(), "1.1.0".into()))
        );

        // A tampered previous version is refused and state stays as it was.
        let prev_exe = store
            .version_dir("fillwords", "1.0.0")
            .join("fillwords-1.0.0-windows-x86_64.exe");
        fs::write(&prev_exe, b"exe 1.0.X").expect("tamper");
        let err = store
            .rollback("fillwords", Channel::Stable)
            .expect_err("tampered");
        assert!(err.contains("SHA-256"), "{err}");
        assert_eq!(
            store
                .installed("fillwords", Channel::Stable)
                .expect("cur")
                .version,
            "1.1.0"
        );
    }

    #[test]
    fn tampered_downloads_are_rejected_and_nothing_switches() {
        let t = TempDir::new("tamper");
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("fillwords");
        publish(&src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("1.0.0");

        publish(&src, "fillwords", "1.1.0", false, "2026-12-02T00:00:00Z");
        // Same size, different bytes.
        src.set_blob(
            "v1.1.0",
            "fillwords-1.1.0-windows-x86_64.exe",
            b"exe 1.1.X".to_vec(),
        );
        let err = store
            .sync(&bot, Channel::Stable, &src)
            .expect_err("sha mismatch");
        assert!(err.contains("SHA-256"), "{err}");
        assert_eq!(
            store
                .installed("fillwords", Channel::Stable)
                .expect("cur")
                .version,
            "1.0.0"
        );
        assert!(!store.version_dir("fillwords", "1.1.0").exists());
        assert!(!store.bot_dir("fillwords").join("staging").exists());

        // Longer than the manifest says.
        src.set_blob(
            "v1.1.0",
            "fillwords-1.1.0-windows-x86_64.exe",
            b"exe 1.1.0 and more".to_vec(),
        );
        let err = store
            .sync(&bot, Channel::Stable, &src)
            .expect_err("too long");
        assert!(err.contains("larger"), "{err}");
        assert_eq!(
            store
                .installed("fillwords", Channel::Stable)
                .expect("cur")
                .version,
            "1.0.0"
        );
    }

    #[test]
    fn hostile_or_foreign_manifests_are_rejected() {
        let t = TempDir::new("hostile");
        let store = Store::new(t.path(), "0.1.0");
        let bot = bot_config("fillwords");

        let src = FakeSource::default();
        let mut files = release_files("fillwords", "1.0.0", b"exe");
        let mut m: serde_json::Value = serde_json::from_slice(&files[0].1).expect("json");
        m["platforms"]["windows-adb"]["file"] = "../../evil.exe".into();
        files[0].1 = serde_json::to_vec(&m).expect("json");
        let refs: Vec<(&str, Vec<u8>)> =
            files.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
        src.add("v1.0.0", false, "2026-12-01T00:00:00Z", &refs);
        let err = store
            .sync(&bot, Channel::Stable, &src)
            .expect_err("traversal");
        assert!(err.contains("bare file name"), "{err}");
        assert!(!t.path().join("evil.exe").exists());

        let src = FakeSource::default();
        publish(&src, "otherbot", "1.0.0", false, "2026-12-01T00:00:00Z");
        assert!(store
            .sync(&bot, Channel::Stable, &src)
            .expect_err("name")
            .contains("otherbot"));

        let newer = Store::new(t.path(), "0.0.9");
        let src = FakeSource::default();
        publish(&src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z");
        assert!(newer
            .sync(&bot, Channel::Stable, &src)
            .expect_err("min")
            .contains("needs manager"));
        assert!(store.load_state("fillwords").channels.is_empty());
    }

    pub fn run_record(version: &str, outcome: &str) -> RunRecord {
        RunRecord {
            run_id: "r".into(),
            bot: "fillwords".into(),
            version: version.into(),
            channel: "stable".into(),
            device: "D".into(),
            started_ts: 1,
            finished_ts: 2,
            duration_ms: 1,
            exit_code: Some(0),
            outcome: outcome.into(),
            timeout: None,
            levels_done: 0,
            events: BTreeMap::new(),
            invalid_lines: 0,
            protocol_warnings: vec![],
            report_present: true,
            report_outcome: None,
            errors_total: 0,
            fatal_error: None,
            unknowns: BTreeMap::new(),
            new_unknown_reasons: vec![],
            collected_files: vec![],
            run_dir: String::new(),
            collected_dir: None,
            needs_triage: false,
            triage_reasons: vec![],
            auto_rolled_back: false,
            rolled_back_from: None,
            rolled_back_to: None,
        }
    }

    #[test]
    fn verdicts() {
        let cfg = HealthCheckConfig::default();
        let v = |r: &RunRecord| verdict(&cfg, r);
        assert_eq!(v(&run_record("1.0.0", "ok")), Verdict::Ok);
        for o in ["error", "bad_args", "stuck"] {
            assert!(
                matches!(v(&run_record("1.0.0", o)), Verdict::Fail(_)),
                "{o}"
            );
        }
        for o in [
            "device",
            "cancelled",
            "unsupported_game",
            "root_required",
            "spawn_error",
        ] {
            assert_eq!(v(&run_record("1.0.0", o)), Verdict::Neutral, "{o}");
        }
        let mut t = run_record("1.0.0", "timeout");
        t.timeout = Some("stall".into());
        t.levels_done = 3;
        assert!(matches!(v(&t), Verdict::Fail(_)), "a stall fails");
        t.timeout = Some("wall".into());
        assert_eq!(v(&t), Verdict::Ok, "a productive wall timeout is healthy");
        t.levels_done = 0;
        assert!(matches!(v(&t), Verdict::Fail(_)));
        let mut p = run_record("1.0.0", "ok");
        p.protocol_warnings.push("no finished event".into());
        assert!(matches!(v(&p), Verdict::Fail(r) if r.contains("protocol")));
        let mut d = run_record("1.0.0", "device");
        d.protocol_warnings.push("no finished event".into());
        assert!(matches!(v(&d), Verdict::Fail(_)), "violations are bot bugs");
        let mut s = run_record("1.0.0", "spawn_error");
        s.protocol_warnings.push("cannot start".into());
        assert_eq!(v(&s), Verdict::Neutral);
    }

    fn two_versions(t: &TempDir) -> (Store, FakeSource, BotConfig) {
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("fillwords");
        publish(&src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("1.0.0");
        publish(&src, "fillwords", "1.1.0", false, "2026-12-02T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("1.1.0");
        (store, src, bot)
    }

    fn fail() -> Verdict {
        Verdict::Fail("outcome error".into())
    }

    #[test]
    fn health_gate_promotes_after_clean_runs() {
        let t = TempDir::new("health-ok");
        let (store, _, _) = two_versions(&t);
        let store = store.with_health_check(HealthCheckConfig {
            min_success_runs: 2,
            ..HealthCheckConfig::default()
        });
        let ch = |s: &Store| s.load_state("fillwords").channels["stable"].clone();
        assert!(matches!(ch(&store).health, Health::Pending { .. }));
        let r = |v: &Verdict| store.record_run("fillwords", Channel::Stable, "1.1.0", v);
        assert_eq!(
            r(&fail()),
            Ok(HealthEvent::Counted {
                consecutive_ok: 0,
                consecutive_fail: 1
            })
        );
        assert_eq!(r(&Verdict::Neutral), Ok(HealthEvent::NotTracked));
        assert_eq!(
            r(&Verdict::Ok),
            Ok(HealthEvent::Counted {
                consecutive_ok: 1,
                consecutive_fail: 0
            }),
            "a success resets the failure streak"
        );
        assert_eq!(r(&Verdict::Ok), Ok(HealthEvent::Promoted));
        assert_eq!(ch(&store).health, Health::Healthy);
        // Once healthy, failures no longer roll back.
        assert_eq!(r(&fail()), Ok(HealthEvent::NotTracked));
        assert_eq!(r(&fail()), Ok(HealthEvent::NotTracked));
        assert_eq!(ch(&store).current.as_deref(), Some("1.1.0"));
        // A run of a version that is no longer current is ignored.
        assert_eq!(
            store.record_run("fillwords", Channel::Stable, "1.0.0", &fail()),
            Ok(HealthEvent::NotTracked)
        );
    }

    #[test]
    fn repeated_failures_roll_back_quarantine_and_sync_skips() {
        let t = TempDir::new("health-rollback");
        let (store, src, bot) = two_versions(&t);
        let r = |v: &Verdict| store.record_run("fillwords", Channel::Stable, "1.1.0", v);
        assert!(matches!(r(&fail()), Ok(HealthEvent::Counted { .. })));
        assert!(matches!(r(&Verdict::Neutral), Ok(HealthEvent::NotTracked)));
        assert_eq!(
            r(&fail()),
            Ok(HealthEvent::RolledBack {
                from: "1.1.0".into(),
                to: "1.0.0".into()
            })
        );
        let ch = store.load_state("fillwords").channels["stable"].clone();
        assert_eq!(ch.current.as_deref(), Some("1.0.0"));
        assert_eq!(ch.previous.as_deref(), Some("1.1.0"));
        assert_eq!(ch.health, Health::Healthy);
        assert_eq!(ch.quarantined.len(), 1);
        assert_eq!(ch.quarantined[0].version, "1.1.0");
        assert!(ch.quarantined[0].reason.contains("2 consecutive"));

        // sync does not reinstall the quarantined release.
        assert_eq!(
            store.sync(&bot, Channel::Stable, &src),
            Ok(SyncOutcome::Quarantined("1.1.0".into()))
        );
        assert_eq!(
            store
                .installed("fillwords", Channel::Stable)
                .expect("cur")
                .version,
            "1.0.0"
        );
        // A newer release installs, and the older quarantine entry is dropped.
        publish(&src, "fillwords", "1.2.0", false, "2026-12-03T00:00:00Z");
        assert_eq!(
            store.sync(&bot, Channel::Stable, &src),
            Ok(SyncOutcome::Installed {
                version: "1.2.0".into(),
                previous: Some("1.0.0".into())
            })
        );
        let ch = store.load_state("fillwords").channels["stable"].clone();
        assert!(ch.quarantined.is_empty());
        assert!(matches!(ch.health, Health::Pending { .. }));
    }

    #[test]
    fn unquarantine_lets_sync_install_again() {
        let t = TempDir::new("unquarantine");
        let (store, src, bot) = two_versions(&t);
        for _ in 0..2 {
            store
                .record_run("fillwords", Channel::Stable, "1.1.0", &fail())
                .expect("record");
        }
        assert_eq!(
            store.unquarantine("fillwords", Channel::Stable, Some("9.9.9")),
            Ok(vec![])
        );
        assert_eq!(
            store.unquarantine("fillwords", Channel::Stable, None),
            Ok(vec!["1.1.0".to_string()])
        );
        assert_eq!(
            store.sync(&bot, Channel::Stable, &src),
            Ok(SyncOutcome::Installed {
                version: "1.1.0".into(),
                previous: Some("1.0.0".into())
            })
        );
    }

    #[test]
    fn no_previous_or_broken_previous_cannot_roll_back() {
        let t = TempDir::new("health-noprev");
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("fillwords");
        publish(&src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z");
        store.sync(&bot, Channel::Stable, &src).expect("1.0.0");
        let r = || store.record_run("fillwords", Channel::Stable, "1.0.0", &fail());
        r().expect("1");
        assert!(matches!(r(), Ok(HealthEvent::CannotRollBack(e)) if e.contains("no previous")));
        assert!(matches!(
            store.load_state("fillwords").channels["stable"].health,
            Health::Pending {
                consecutive_fail: 2,
                ..
            }
        ));

        // Disabled gate: installs start healthy and nothing is counted.
        let t2 = TempDir::new("health-off");
        let off = Store::new(t2.path(), "0.1.0").with_health_check(HealthCheckConfig {
            enabled: false,
            ..HealthCheckConfig::default()
        });
        off.sync(&bot, Channel::Stable, &src).expect("sync");
        assert_eq!(
            off.load_state("fillwords").channels["stable"].health,
            Health::Healthy
        );
        assert_eq!(
            off.record_run("fillwords", Channel::Stable, "1.0.0", &fail()),
            Ok(HealthEvent::NotTracked)
        );
    }

    #[test]
    fn phase2_state_files_still_load() {
        let t = TempDir::new("state-compat");
        let store = Store::new(t.path(), "0.1.0");
        let p = store.state_path("fillwords");
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(
            &p,
            br#"{"bot":"fillwords","channels":{"beta":{"current":"0.2.0-beta.1","previous":null,"tag":"v0.2.0-beta.1","updated_ts":5}}}"#,
        )
        .expect("w");
        let s = store.load_state("fillwords");
        let beta = &s.channels["beta"];
        assert_eq!(beta.current.as_deref(), Some("0.2.0-beta.1"));
        assert_eq!(beta.health, Health::Healthy);
        assert!(beta.quarantined.is_empty());
        let round: BotState =
            serde_json::from_slice(&serde_json::to_vec(&s).expect("ser")).expect("de");
        assert_eq!(round, s);
        let pending = serde_json::to_value(Health::Pending {
            consecutive_ok: 1,
            consecutive_fail: 0,
            installed_ts: 9,
        })
        .expect("json");
        assert_eq!(pending["state"], "pending");
    }

    #[test]
    fn channels_are_independent() {
        let t = TempDir::new("channels");
        let store = Store::new(t.path(), "0.1.0");
        let src = FakeSource::default();
        let bot = bot_config("fillwords");
        publish(&src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z");
        publish(
            &src,
            "fillwords",
            "1.1.0-beta.1",
            true,
            "2026-12-02T00:00:00Z",
        );
        store.sync(&bot, Channel::Stable, &src).expect("stable");
        store.sync(&bot, Channel::Beta, &src).expect("beta");
        assert_eq!(
            store
                .installed("fillwords", Channel::Stable)
                .expect("s")
                .version,
            "1.0.0"
        );
        assert_eq!(
            store
                .installed("fillwords", Channel::Beta)
                .expect("b")
                .version,
            "1.1.0-beta.1"
        );
        store.gc("fillwords");
        assert_eq!(
            store.versions_on_disk("fillwords"),
            vec!["1.0.0", "1.1.0-beta.1"]
        );
    }
}
