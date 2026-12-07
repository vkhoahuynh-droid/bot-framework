//! `bot.json` (protocols/bot-contract.md, schema 1) as the Windows manager reads it.

use crate::util::is_safe_file_name;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;

pub const SCHEMA: u64 = 1;
pub const PROTOCOL: u64 = 1;
pub const PLATFORM: &str = "windows-adb";
pub const MANIFEST_FILE: &str = "bot.json";

/// Flags the manager sets itself; an asset or `extra_args` may not take them over.
pub const MANAGER_FLAGS: &[&str] = &[
    "--platform",
    "--device",
    "--adb",
    "--shell",
    "--su",
    "--rish",
    "--input-mode",
    "--artifacts",
    "--max-levels",
    "--target-level",
    "--report",
    "--allow-untested-version",
    "--help",
    "--version",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub schema: u64,
    pub name: String,
    pub version: String,
    pub protocol: u64,
    #[serde(rename = "minManagerVersion")]
    pub min_manager_version: String,
    pub package: String,
    #[serde(rename = "versionCodes")]
    pub version_codes: Vec<u64>,
    pub root: String,
    pub platforms: BTreeMap<String, PlatformFile>,
    #[serde(default)]
    pub assets: Vec<AssetFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlatformFile {
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub arch: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shells: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssetFile {
    pub name: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub platforms: Vec<String>,
    pub arg: String,
}

/// One file the Windows manager downloads: the executable or an asset passed via `arg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRef {
    pub label: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    /// `None` for the executable, `Some(flag)` for an asset.
    pub arg: Option<String>,
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("bot.json is not a valid manifest: {e}"))
    }

    /// Contract checks plus the manager gates (schema/protocol support, minManagerVersion,
    /// a `windows-adb` build). Returns every problem found.
    pub fn validate(&self, manager_version: &str) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.schema != SCHEMA {
            errors.push(format!(
                "schema {} is not supported (this manager reads schema {SCHEMA})",
                self.schema
            ));
        }
        if self.protocol != PROTOCOL {
            errors.push(format!(
                "protocol {} is not supported (this manager speaks protocol {PROTOCOL})",
                self.protocol
            ));
        }
        if self.name.is_empty()
            || !self
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            errors.push(format!("name {:?} must match [a-z0-9-]+", self.name));
        }
        if Version::parse(&self.version).is_none() {
            errors.push(format!("version {:?} is not SemVer", self.version));
        }
        match (
            Version::parse(&self.min_manager_version),
            Version::parse(manager_version),
        ) {
            (Some(min), Some(me)) if min > me => errors.push(format!(
                "needs manager {} or newer (this is {manager_version})",
                self.min_manager_version
            )),
            (None, _) => errors.push(format!(
                "minManagerVersion {:?} is not SemVer",
                self.min_manager_version
            )),
            _ => {}
        }
        if !is_package_name(&self.package) {
            errors.push(format!(
                "package {:?} is not an Android package",
                self.package
            ));
        }
        if self.version_codes.is_empty()
            || self.version_codes.contains(&0)
            || self.version_codes.windows(2).any(|w| w[0] >= w[1])
        {
            errors.push("versionCodes must be non-empty, positive and strictly ascending".into());
        }
        if !matches!(self.root.as_str(), "optional" | "required" | "unused") {
            errors.push(format!(
                "root {:?} must be optional, required or unused",
                self.root
            ));
        }
        match self.platforms.get(PLATFORM) {
            None => errors.push(format!("no {PLATFORM} build in this release")),
            Some(p) => {
                check_file(
                    &format!("platforms.{PLATFORM}"),
                    &p.file,
                    &p.sha256,
                    p.size,
                    &mut errors,
                );
                if !matches!(p.arch.as_str(), "x86_64" | "aarch64") {
                    errors.push(format!(
                        "platforms.{PLATFORM}.arch {:?} is not supported",
                        p.arch
                    ));
                }
            }
        }
        let mut names = Vec::new();
        for (i, a) in self.assets.iter().enumerate() {
            let label = format!("assets[{i}]");
            if !a.platforms.iter().any(|p| p == PLATFORM) {
                continue;
            }
            check_file(&label, &a.file, &a.sha256, a.size, &mut errors);
            if !is_flag(&a.arg) || MANAGER_FLAGS.contains(&a.arg.as_str()) {
                errors.push(format!(
                    "{label}.arg {:?} must be a bot flag the manager does not set itself",
                    a.arg
                ));
            }
            names.push(a.file.clone());
        }
        if let Some(p) = self.platforms.get(PLATFORM) {
            names.push(p.file.clone());
        }
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        if sorted.len() != names.len() {
            errors.push("file names must be unique".into());
        }
        if names.iter().any(|n| n == MANIFEST_FILE) {
            errors.push(format!("{MANIFEST_FILE} is a reserved file name"));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// The executable first, then the assets that list `windows-adb`.
    pub fn windows_files(&self) -> Vec<FileRef> {
        let mut out = Vec::new();
        if let Some(p) = self.platforms.get(PLATFORM) {
            out.push(FileRef {
                label: format!("platforms.{PLATFORM}"),
                file: p.file.clone(),
                sha256: p.sha256.clone(),
                size: p.size,
                arg: None,
            });
        }
        for (i, a) in self.assets.iter().enumerate() {
            if a.platforms.iter().any(|p| p == PLATFORM) {
                out.push(FileRef {
                    label: format!("assets[{i}] {}", a.name),
                    file: a.file.clone(),
                    sha256: a.sha256.clone(),
                    size: a.size,
                    arg: Some(a.arg.clone()),
                });
            }
        }
        out
    }

    pub fn root_required(&self) -> bool {
        self.root == "required"
    }

    pub fn supports_version_code(&self, code: u64) -> bool {
        self.version_codes.contains(&code)
    }
}

fn check_file(label: &str, file: &str, sha256: &str, size: u64, errors: &mut Vec<String>) {
    if !is_safe_file_name(file) {
        errors.push(format!("{label}.file {file:?} must be a bare file name"));
    }
    if sha256.len() != 64 || !sha256.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        errors.push(format!(
            "{label}.sha256 must be 64 lowercase hex characters"
        ));
    }
    if size == 0 {
        errors.push(format!("{label}.size must be positive"));
    }
}

fn is_flag(s: &str) -> bool {
    s.len() > 2
        && s.starts_with("--")
        && s[2..]
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !s[2..].starts_with('-')
}

fn is_package_name(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| {
            p.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// SemVer 2.0 version with precedence ordering (build metadata ignored).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub core: (u64, u64, u64),
    pub pre: Vec<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let nums: Vec<&str> = core.split('.').collect();
        if nums.len() != 3 {
            return None;
        }
        let mut n = [0u64; 3];
        for (i, part) in nums.iter().enumerate() {
            if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
                return None;
            }
            n[i] = part.parse().ok()?;
        }
        let pre: Vec<String> = match pre {
            None => Vec::new(),
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(str::to_string).collect();
                let ok = ids.iter().all(|id| {
                    !id.is_empty()
                        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                        && !(id.len() > 1
                            && id.starts_with('0')
                            && id.chars().all(|c| c.is_ascii_digit()))
                });
                if !ok {
                    return None;
                }
                ids
            }
        };
        Some(Version {
            core: (n[0], n[1], n[2]),
            pre,
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(&other.pre) {
                        let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample() -> Manifest {
        Manifest::parse(
            br#"{
          "schema": 1, "name": "fillwords", "version": "0.2.0-beta.1", "protocol": 1,
          "minManagerVersion": "0.1.0", "package": "com.openmygame.games.android.fillwordsoffline",
          "versionCodes": [300871], "root": "optional", "futureKey": true,
          "platforms": {
            "windows-adb": {"file": "fillwords-0.2.0-beta.1-windows-x86_64.exe",
              "sha256": "d6fa890b24cf5bcfbe87a83fcf898a0ae6a4fd38481fc5b57138e780981e4516", "size": 4539904, "arch": "x86_64"},
            "android-local": {"file": "fillwords-0.2.0-beta.1-android-aarch64",
              "sha256": "22b943d127b7b41a8abae568e088d3faa73b822d5cc84439059c0b1f13ba5f02", "size": 7, "arch": "aarch64", "shells": ["su", "shizuku"]}
          },
          "assets": [{"name": "injector", "file": "fillwords-inject-0.2.0-beta.1.jar",
            "sha256": "545f2fbca1bd07b3e5381cf570275cb4127ee9622b5a8eac1b476abce0e0799d", "size": 6200,
            "platforms": ["windows-adb", "android-local"], "arg": "--injector-jar"}]
        }"#,
        )
        .expect("sample manifest")
    }

    #[test]
    fn real_fillwords_manifest_is_valid_and_lists_windows_files() {
        let m = sample();
        assert_eq!(m.validate("0.1.0"), Ok(()));
        let files = m.windows_files();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].arg, None);
        assert_eq!(files[0].file, "fillwords-0.2.0-beta.1-windows-x86_64.exe");
        assert_eq!(files[1].arg.as_deref(), Some("--injector-jar"));
        assert!(!m.root_required());
        assert!(m.supports_version_code(300871));
        assert!(!m.supports_version_code(300872));
    }

    fn rejects(edit: impl Fn(&mut Manifest), expected: &str) {
        let mut m = sample();
        edit(&mut m);
        let errors = m.validate("0.1.0").expect_err("must be rejected");
        assert!(errors.iter().any(|e| e.contains(expected)), "{errors:?}");
    }

    #[test]
    fn rejects_contract_and_manager_gate_violations() {
        rejects(|m| m.schema = 2, "schema 2 is not supported");
        rejects(|m| m.protocol = 2, "protocol 2");
        rejects(
            |m| m.min_manager_version = "0.2.0".into(),
            "needs manager 0.2.0",
        );
        rejects(
            |m| m.min_manager_version = "latest".into(),
            "minManagerVersion",
        );
        rejects(|m| m.version = "1.0".into(), "not SemVer");
        rejects(|m| m.name = "Fill Words".into(), "name");
        rejects(|m| m.package = "fillwords".into(), "package");
        rejects(|m| m.version_codes = vec![2, 1], "versionCodes");
        rejects(|m| m.version_codes.clear(), "versionCodes");
        rejects(|m| m.root = "maybe".into(), "root");
        rejects(
            |m| {
                m.platforms.remove(PLATFORM);
            },
            "no windows-adb build",
        );
        for bad in ["../evil.exe", "dir\\evil.exe", "C:evil.exe", "a/b.exe"] {
            rejects(
                |m| m.platforms.get_mut(PLATFORM).expect("p").file = bad.into(),
                "bare file name",
            );
            rejects(|m| m.assets[0].file = bad.into(), "bare file name");
        }
        rejects(
            |m| m.platforms.get_mut(PLATFORM).expect("p").sha256 = "A".repeat(64),
            "sha256",
        );
        rejects(
            |m| m.platforms.get_mut(PLATFORM).expect("p").size = 0,
            "size",
        );
        rejects(|m| m.assets[0].arg = "--device".into(), "arg");
        rejects(|m| m.assets[0].arg = "injector-jar".into(), "arg");
        rejects(|m| m.assets[0].file = "bot.json".into(), "reserved");
        rejects(
            |m| m.assets[0].file = m.platforms[PLATFORM].file.clone(),
            "unique",
        );
    }

    #[test]
    fn assets_for_other_platforms_are_ignored() {
        let mut m = sample();
        m.assets[0].platforms = vec!["android-local".into()];
        m.assets[0].arg = "--device".into();
        assert_eq!(m.validate("0.1.0"), Ok(()));
        assert_eq!(m.windows_files().len(), 1);
    }

    #[test]
    fn semver_precedence() {
        let v = |s: &str| Version::parse(s).expect(s);
        assert!(v("1.0.0-alpha") < v("1.0.0-alpha.1"));
        assert!(v("1.0.0-alpha.1") < v("1.0.0-alpha.beta"));
        assert!(v("1.0.0-beta.2") < v("1.0.0-beta.11"));
        assert!(v("1.0.0-rc.1") < v("1.0.0"));
        assert!(v("0.2.0") > v("0.1.9"));
        assert_eq!(v("1.0.0+build.1"), v("1.0.0"));
        for bad in ["1.0", "01.0.0", "1.0.0-", "1.0.0-01", "v1.0.0", "1.0.0.0"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
    }
}
