//! Installed bot versions: `<data_dir>/store/<bot>/versions/<version>/` plus `state.json`.
//!
//! A version is downloaded into `staging/`, every file is checked against the manifest's size
//! and SHA-256, and only then is the folder renamed into `versions/` and `state.json` switched
//! (written to `.tmp`, synced, renamed). Each channel keeps `current` and `previous`, and the
//! previous version stays on disk for rollback.

use crate::config::{BotConfig, Channel};
use crate::manifest::{Manifest, MANIFEST_FILE};
use crate::release::{select_release, ReleaseSource};
use crate::util::{now_ms, sha256_file, sha256_hex, write_atomic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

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
}

/// A verified installed version, ready to run.
#[derive(Debug, Clone)]
pub struct Installed {
    pub version: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub exe: PathBuf,
    /// `(flag, absolute path)` for each `windows-adb` asset.
    pub assets: Vec<(String, PathBuf)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    NoRelease,
    UpToDate(String),
    Installed {
        version: String,
        previous: Option<String>,
    },
}

pub struct Store {
    root: PathBuf,
    manager_version: String,
}

impl Store {
    pub fn new(data_dir: &Path, manager_version: &str) -> Self {
        Store {
            root: data_dir.join("store"),
            manager_version: manager_version.to_string(),
        }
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
        let mut exe = None;
        let mut assets = Vec::new();
        for f in manifest.windows_files() {
            let path = dir.join(&f.file);
            check_file(&path, f.size, &f.sha256).map_err(|e| format!("{bot} {version}: {e}"))?;
            match f.arg {
                None => exe = Some(path),
                Some(arg) => assets.push((arg, path)),
            }
        }
        Ok(Installed {
            version: version.to_string(),
            exe: exe.ok_or("no windows-adb executable")?,
            dir,
            manifest,
            assets,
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
        let current = state
            .channels
            .get(channel.as_str())
            .and_then(|c| c.current.clone());
        if current.as_deref() == Some(version.as_str())
            && self.verify_version(&bot.name, &version).is_ok()
        {
            return Ok(SyncOutcome::UpToDate(version));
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
            for f in manifest.windows_files() {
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
        }
        ch.tag = tag.map(str::to_string);
        ch.updated_ts = now_ms();
        self.save_state(bot, &state)?;
        Ok(old.filter(|o| o != version))
    }

    /// Swaps `current` and `previous` of a channel after re-verifying the previous version.
    pub fn rollback(&self, bot: &str, channel: Channel) -> Result<(String, String), String> {
        let mut state = self.load_state(bot);
        let ch = state
            .channels
            .get_mut(channel.as_str())
            .ok_or_else(|| format!("{bot} has no {} install", channel.as_str()))?;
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
        self.save_state(bot, &state)?;
        Ok((current, previous))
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
        let inst = store
            .installed("fillwords", Channel::Beta)
            .expect("installed");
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
