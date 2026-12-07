//! GitHub Releases: listing, channel selection and asset downloads.

use crate::config::Channel;
use crate::manifest::MANIFEST_FILE;
use serde::Deserialize;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Release {
    #[serde(default)]
    pub id: u64,
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub id: u64,
    pub name: String,
    pub size: u64,
}

impl Release {
    pub fn asset(&self, name: &str) -> Option<&ReleaseAsset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// Where releases come from. The GitHub client is the real one; tests use an in-memory source.
pub trait ReleaseSource: Send + Sync {
    fn list_releases(&self, repo: &str) -> Result<Vec<Release>, String>;
    /// Streams an asset into `out`, failing if it is larger than `max_bytes`. Returns bytes written.
    fn download(
        &self,
        repo: &str,
        asset: &ReleaseAsset,
        out: &mut dyn Write,
        max_bytes: u64,
    ) -> Result<u64, String>;
}

/// The channel comes from GitHub's `prerelease` flag, never from the version string:
/// `stable` takes the newest published non-pre-release, `beta` the newest published release of
/// any kind. Releases without a `bot.json` asset are ignored.
pub fn select_release(releases: &[Release], channel: Channel) -> Option<&Release> {
    let mut best: Option<&Release> = None;
    for r in releases {
        if r.draft || r.asset(MANIFEST_FILE).is_none() {
            continue;
        }
        if channel == Channel::Stable && r.prerelease {
            continue;
        }
        // GitHub lists newest first; a strictly later publish date wins over list order.
        best = match best {
            None => Some(r),
            Some(b)
                if r.published_at.as_deref().unwrap_or("")
                    > b.published_at.as_deref().unwrap_or("") =>
            {
                Some(r)
            }
            keep => keep,
        };
    }
    best
}

/// Copies at most `max_bytes` (fails on more) from `reader` to `out`.
pub fn copy_limited(
    reader: &mut dyn Read,
    out: &mut dyn Write,
    max_bytes: u64,
) -> Result<u64, String> {
    let mut limited = reader.take(max_bytes.saturating_add(1));
    let n = std::io::copy(&mut limited, out).map_err(|e| format!("download interrupted: {e}"))?;
    if n > max_bytes {
        return Err(format!(
            "download is larger than the expected {max_bytes} bytes"
        ));
    }
    Ok(n)
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    /// Present when the "issue" is a pull request (the issues API lists both).
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
}

/// GitHub writes for the fix loop: a draft release that holds diagnostic bundles, labels and
/// `bot-failure` issues. The GitHub client is the real one; tests use an in-memory fake.
pub trait GitHubWrite: Send + Sync {
    fn has_token(&self) -> bool;
    /// The draft release with this tag, if one exists (drafts are visible only with a token
    /// that can push to the repo).
    fn find_draft_release(&self, repo: &str, tag: &str) -> Result<Option<Release>, String>;
    fn create_draft_release(
        &self,
        repo: &str,
        tag: &str,
        name: &str,
        body: &str,
    ) -> Result<Release, String>;
    fn delete_asset(&self, repo: &str, asset_id: u64) -> Result<(), String>;
    fn upload_asset(
        &self,
        repo: &str,
        release_id: u64,
        name: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<ReleaseAsset, String>;
    /// Creates the label unless it already exists.
    fn ensure_label(&self, repo: &str, name: &str, color: &str, desc: &str) -> Result<(), String>;
    /// Open issues (not pull requests) carrying `label`.
    fn open_issues(&self, repo: &str, label: &str) -> Result<Vec<Issue>, String>;
    fn create_issue(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<Issue, String>;
    fn comment_issue(&self, repo: &str, number: u64, body: &str) -> Result<(), String>;
}

/// Percent-encodes a URL query value (RFC 3986 unreserved characters pass through).
pub fn query_value(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Asset uploads go to a separate host: `uploads.github.com` for github.com, `/api/uploads`
/// on GitHub Enterprise, and the API base itself for anything else (local test servers).
pub fn upload_base(api_base: &str) -> String {
    let b = api_base.trim_end_matches('/');
    if b == crate::config::DEFAULT_API_BASE {
        "https://uploads.github.com".into()
    } else if let Some(host) = b.strip_suffix("/api/v3") {
        format!("{host}/api/uploads")
    } else {
        b.to_string()
    }
}

#[derive(Clone)]
pub struct GitHubClient {
    api_base: String,
    upload_base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl std::fmt::Debug for GitHubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubClient")
            .field("api_base", &self.api_base)
            .field("upload_base", &self.upload_base)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

const USER_AGENT: &str = concat!("bot-manager/", env!("CARGO_PKG_VERSION"));

impl GitHubClient {
    pub fn new(api_base: &str, token: Option<String>) -> Result<Self, String> {
        let tls = native_tls::TlsConnector::new().map_err(|e| format!("TLS setup failed: {e}"))?;
        let agent = ureq::AgentBuilder::new()
            .tls_connector(Arc::new(tls))
            // Redirects are followed by hand so the token never leaves the API host.
            .redirects(0)
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(120))
            .user_agent(USER_AGENT)
            .build();
        Ok(GitHubClient {
            api_base: api_base.trim_end_matches('/').to_string(),
            upload_base: upload_base(api_base),
            token: token.filter(|t| !t.trim().is_empty()),
            agent,
        })
    }

    fn api(&self, path: &str, accept: &str) -> ureq::Request {
        self.authed("GET", &format!("{}{path}", self.api_base), accept)
    }

    /// A request carrying the token. Only ever called with URLs built from `api_base` or
    /// `upload_base`, so the token reaches GitHub's own hosts and nothing else.
    fn authed(&self, method: &str, url: &str, accept: &str) -> ureq::Request {
        let mut req = self
            .agent
            .request(method, url)
            .set("Accept", accept)
            .set("X-GitHub-Api-Version", "2022-11-28");
        if let Some(t) = &self.token {
            req = req.set("Authorization", &format!("Bearer {t}"));
        }
        req
    }

    /// Sends a call with an optional body. Errors carry the HTTP status when there was one.
    fn send(
        &self,
        what: &str,
        method: &str,
        url: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<(u16, Vec<u8>), (Option<u16>, String)> {
        let req = self.authed(method, url, "application/vnd.github+json");
        let resp = match body {
            Some((content_type, bytes)) => req.set("Content-Type", content_type).send_bytes(bytes),
            None => req.call(),
        }
        .map_err(|e| {
            let code = match &e {
                ureq::Error::Status(c, _) => Some(*c),
                ureq::Error::Transport(_) => None,
            };
            (code, self.describe_error(what, e))
        })?;
        let status = resp.status();
        let mut out = Vec::new();
        copy_limited(&mut resp.into_reader(), &mut out, 16 << 20)
            .map_err(|e| (None, format!("{what}: {e}")))?;
        Ok((status, out))
    }

    fn json_call<T: serde::de::DeserializeOwned>(
        &self,
        what: &str,
        method: &str,
        url: &str,
        body: Option<&serde_json::Value>,
        expect: &[u16],
    ) -> Result<T, String> {
        let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        let (status, out) = self
            .send(
                what,
                method,
                url,
                bytes.as_deref().map(|b| ("application/json", b)),
            )
            .map_err(|(_, e)| e)?;
        if !expect.contains(&status) {
            return Err(format!("{what}: unexpected HTTP {status}"));
        }
        serde_json::from_slice(&out).map_err(|e| format!("{what}: bad JSON: {e}"))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.api_base)
    }

    fn describe_error(&self, what: &str, err: ureq::Error) -> String {
        match err {
            ureq::Error::Status(401, _) => format!("{what}: GitHub rejected the token (401)"),
            ureq::Error::Status(403, _) => format!("{what}: forbidden or rate limited (403)"),
            ureq::Error::Status(404, _) if self.token.is_none() => {
                format!(
                    "{what}: not found (404); private repos need the token environment variable"
                )
            }
            ureq::Error::Status(404, _) => {
                format!("{what}: not found (404); check the repo name and the token's access")
            }
            ureq::Error::Status(code, resp) => {
                // GitHub's error `message` (never echoes the token) helps with 422s.
                let message = resp
                    .into_string()
                    .ok()
                    .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
                    .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(String::from))
                    .map(|m| format!(": {}", m.chars().take(200).collect::<String>()))
                    .unwrap_or_default();
                format!("{what}: HTTP {code}{message}")
            }
            ureq::Error::Transport(t) => format!("{what}: {}", t.kind()),
        }
    }
}

impl GitHubWrite for GitHubClient {
    fn has_token(&self) -> bool {
        self.token.is_some()
    }

    fn find_draft_release(&self, repo: &str, tag: &str) -> Result<Option<Release>, String> {
        for page in 1..=10 {
            let list: Vec<Release> = self.json_call(
                &format!("list releases of {repo}"),
                "GET",
                &self.url(&format!("/repos/{repo}/releases?per_page=100&page={page}")),
                None,
                &[200],
            )?;
            if let Some(r) = list.iter().find(|r| r.draft && r.tag_name == tag) {
                return Ok(Some(r.clone()));
            }
            if list.len() < 100 {
                break;
            }
        }
        Ok(None)
    }

    fn create_draft_release(
        &self,
        repo: &str,
        tag: &str,
        name: &str,
        body: &str,
    ) -> Result<Release, String> {
        // A pre-release draft without bot.json: managers never install it, even if published.
        let req = serde_json::json!({
            "tag_name": tag, "name": name, "body": body, "draft": true, "prerelease": true,
        });
        self.json_call(
            &format!("create draft release {tag} on {repo}"),
            "POST",
            &self.url(&format!("/repos/{repo}/releases")),
            Some(&req),
            &[201],
        )
    }

    fn delete_asset(&self, repo: &str, asset_id: u64) -> Result<(), String> {
        let what = format!("delete asset {asset_id} on {repo}");
        let url = self.url(&format!("/repos/{repo}/releases/assets/{asset_id}"));
        match self.send(&what, "DELETE", &url, None) {
            Ok((204 | 200, _)) | Err((Some(404), _)) => Ok(()),
            Ok((status, _)) => Err(format!("{what}: unexpected HTTP {status}")),
            Err((_, e)) => Err(e),
        }
    }

    fn upload_asset(
        &self,
        repo: &str,
        release_id: u64,
        name: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<ReleaseAsset, String> {
        let what = format!("upload {name} to {repo}");
        let url = format!(
            "{}/repos/{repo}/releases/{release_id}/assets?name={}",
            self.upload_base,
            query_value(name)
        );
        let (status, out) = self
            .send(&what, "POST", &url, Some((content_type, bytes)))
            .map_err(|(_, e)| e)?;
        if status != 201 {
            return Err(format!("{what}: unexpected HTTP {status}"));
        }
        serde_json::from_slice(&out).map_err(|e| format!("{what}: bad JSON: {e}"))
    }

    fn ensure_label(&self, repo: &str, name: &str, color: &str, desc: &str) -> Result<(), String> {
        let what = format!("create label {name} on {repo}");
        let body = serde_json::json!({"name": name, "color": color, "description": desc});
        let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        let url = self.url(&format!("/repos/{repo}/labels"));
        match self.send(&what, "POST", &url, Some(("application/json", &bytes))) {
            Ok((201 | 200, _)) => Ok(()),
            // 422: the label already exists.
            Err((Some(422), _)) => Ok(()),
            Ok((status, _)) => Err(format!("{what}: unexpected HTTP {status}")),
            Err((_, e)) => Err(e),
        }
    }

    fn open_issues(&self, repo: &str, label: &str) -> Result<Vec<Issue>, String> {
        let mut out = Vec::new();
        for page in 1..=10 {
            let list: Vec<Issue> = self.json_call(
                &format!("list open issues of {repo}"),
                "GET",
                &self.url(&format!(
                    "/repos/{repo}/issues?state=open&labels={}&per_page=100&page={page}",
                    query_value(label)
                )),
                None,
                &[200],
            )?;
            let n = list.len();
            out.extend(list.into_iter().filter(|i| i.pull_request.is_none()));
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }

    fn create_issue(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<Issue, String> {
        let req = serde_json::json!({"title": title, "body": body, "labels": labels});
        self.json_call(
            &format!("open an issue on {repo}"),
            "POST",
            &self.url(&format!("/repos/{repo}/issues")),
            Some(&req),
            &[201],
        )
    }

    fn comment_issue(&self, repo: &str, number: u64, body: &str) -> Result<(), String> {
        let req = serde_json::json!({ "body": body });
        let _: serde_json::Value = self.json_call(
            &format!("comment on {repo}#{number}"),
            "POST",
            &self.url(&format!("/repos/{repo}/issues/{number}/comments")),
            Some(&req),
            &[201],
        )?;
        Ok(())
    }
}

impl ReleaseSource for GitHubClient {
    fn list_releases(&self, repo: &str) -> Result<Vec<Release>, String> {
        let what = format!("list releases of {repo}");
        let resp = self
            .api(
                &format!("/repos/{repo}/releases?per_page=50"),
                "application/vnd.github+json",
            )
            .call()
            .map_err(|e| self.describe_error(&what, e))?;
        if resp.status() != 200 {
            return Err(format!("{what}: unexpected HTTP {}", resp.status()));
        }
        let mut body = Vec::new();
        copy_limited(&mut resp.into_reader(), &mut body, 16 << 20)?;
        serde_json::from_slice(&body).map_err(|e| format!("{what}: bad JSON: {e}"))
    }

    fn download(
        &self,
        repo: &str,
        asset: &ReleaseAsset,
        out: &mut dyn Write,
        max_bytes: u64,
    ) -> Result<u64, String> {
        let what = format!("download {}", asset.name);
        let resp = self
            .api(
                &format!("/repos/{repo}/releases/assets/{}", asset.id),
                "application/octet-stream",
            )
            .call()
            .map_err(|e| self.describe_error(&what, e))?;
        let resp = match resp.status() {
            200 => resp,
            301 | 302 | 303 | 307 | 308 => {
                let location = resp
                    .header("Location")
                    .ok_or_else(|| format!("{what}: redirect without Location"))?
                    .to_string();
                // Signed storage URL: no Authorization header (the storage host rejects it, and
                // the token must not leave GitHub).
                let next = self
                    .agent
                    .get(&location)
                    .set("Accept", "application/octet-stream")
                    .call()
                    .map_err(|e| self.describe_error(&what, e))?;
                if next.status() != 200 {
                    return Err(format!("{what}: HTTP {} from storage", next.status()));
                }
                next
            }
            other => return Err(format!("{what}: unexpected HTTP {other}")),
        };
        copy_limited(&mut resp.into_reader(), out, max_bytes)
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// In-memory releases: assets carry their bytes by id.
    #[derive(Default)]
    pub struct FakeSource {
        pub releases: Mutex<Vec<Release>>,
        pub blobs: Mutex<HashMap<u64, Vec<u8>>>,
        pub downloads: Mutex<Vec<String>>,
    }

    impl FakeSource {
        /// Adds a release (newest last in time) with the given files; returns nothing.
        pub fn add(&self, tag: &str, prerelease: bool, published: &str, files: &[(&str, Vec<u8>)]) {
            let mut blobs = self.blobs.lock().expect("lock");
            let mut assets = Vec::new();
            for (name, bytes) in files {
                let id = blobs.len() as u64 + 1;
                blobs.insert(id, bytes.clone());
                assets.push(ReleaseAsset {
                    id,
                    name: name.to_string(),
                    size: bytes.len() as u64,
                });
            }
            let mut releases = self.releases.lock().expect("lock");
            let id = releases.len() as u64 + 1;
            releases.insert(
                0,
                Release {
                    id,
                    tag_name: tag.into(),
                    draft: false,
                    prerelease,
                    published_at: Some(published.into()),
                    assets,
                },
            );
        }

        pub fn set_blob(&self, tag: &str, name: &str, bytes: Vec<u8>) {
            let releases = self.releases.lock().expect("lock");
            let r = releases
                .iter()
                .find(|r| r.tag_name == tag)
                .expect("release");
            let id = r.asset(name).expect("asset").id;
            self.blobs.lock().expect("lock").insert(id, bytes);
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct FakeIssue {
        pub repo: String,
        pub issue: Issue,
        pub title: String,
        pub labels: Vec<String>,
        pub open: bool,
    }

    /// `(repo, release id, asset name, bytes)` of one upload.
    pub type Upload = (String, u64, String, Vec<u8>);

    /// In-memory GitHub for the fix loop. `fail_issue_create` simulates an outage.
    #[derive(Default)]
    pub struct FakeGitHub {
        pub token: bool,
        pub drafts: Mutex<Vec<(String, Release)>>,
        pub uploads: Mutex<Vec<Upload>>,
        pub deleted_assets: Mutex<Vec<u64>>,
        pub labels: Mutex<Vec<(String, String)>>,
        pub issues: Mutex<Vec<FakeIssue>>,
        pub comments: Mutex<Vec<(String, u64, String)>>,
        pub fail_issue_create: std::sync::atomic::AtomicBool,
        next_id: std::sync::atomic::AtomicU64,
    }

    impl FakeGitHub {
        pub fn new() -> Self {
            FakeGitHub {
                token: true,
                next_id: std::sync::atomic::AtomicU64::new(100),
                ..Default::default()
            }
        }
        fn id(&self) -> u64 {
            self.next_id
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        }
        pub fn issue_count(&self) -> usize {
            self.issues.lock().expect("lock").len()
        }
    }

    impl GitHubWrite for FakeGitHub {
        fn has_token(&self) -> bool {
            self.token
        }
        fn find_draft_release(&self, repo: &str, tag: &str) -> Result<Option<Release>, String> {
            Ok(self
                .drafts
                .lock()
                .map_err(|e| e.to_string())?
                .iter()
                .find(|(r, d)| r == repo && d.tag_name == tag)
                .map(|(_, d)| d.clone()))
        }
        fn create_draft_release(
            &self,
            repo: &str,
            tag: &str,
            _name: &str,
            _body: &str,
        ) -> Result<Release, String> {
            let r = Release {
                id: self.id(),
                tag_name: tag.into(),
                draft: true,
                prerelease: true,
                published_at: None,
                assets: vec![],
            };
            self.drafts
                .lock()
                .map_err(|e| e.to_string())?
                .push((repo.into(), r.clone()));
            Ok(r)
        }
        fn delete_asset(&self, _repo: &str, asset_id: u64) -> Result<(), String> {
            self.deleted_assets
                .lock()
                .map_err(|e| e.to_string())?
                .push(asset_id);
            for (_, d) in self.drafts.lock().map_err(|e| e.to_string())?.iter_mut() {
                d.assets.retain(|a| a.id != asset_id);
            }
            Ok(())
        }
        fn upload_asset(
            &self,
            repo: &str,
            release_id: u64,
            name: &str,
            _content_type: &str,
            bytes: &[u8],
        ) -> Result<ReleaseAsset, String> {
            let asset = ReleaseAsset {
                id: self.id(),
                name: name.into(),
                size: bytes.len() as u64,
            };
            for (r, d) in self.drafts.lock().map_err(|e| e.to_string())?.iter_mut() {
                if r == repo && d.id == release_id {
                    d.assets.push(asset.clone());
                }
            }
            self.uploads.lock().map_err(|e| e.to_string())?.push((
                repo.into(),
                release_id,
                name.into(),
                bytes.to_vec(),
            ));
            Ok(asset)
        }
        fn ensure_label(&self, repo: &str, name: &str, _c: &str, _d: &str) -> Result<(), String> {
            let mut l = self.labels.lock().map_err(|e| e.to_string())?;
            let key = (repo.to_string(), name.to_string());
            if !l.contains(&key) {
                l.push(key);
            }
            Ok(())
        }
        fn open_issues(&self, repo: &str, label: &str) -> Result<Vec<Issue>, String> {
            Ok(self
                .issues
                .lock()
                .map_err(|e| e.to_string())?
                .iter()
                .filter(|i| i.repo == repo && i.open && i.labels.iter().any(|l| l == label))
                .map(|i| i.issue.clone())
                .collect())
        }
        fn create_issue(
            &self,
            repo: &str,
            title: &str,
            body: &str,
            labels: &[String],
        ) -> Result<Issue, String> {
            if self
                .fail_issue_create
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err("open an issue: HTTP 503".into());
            }
            let mut issues = self.issues.lock().map_err(|e| e.to_string())?;
            let number = issues.len() as u64 + 1;
            let issue = Issue {
                number,
                html_url: format!("https://github.com/{repo}/issues/{number}"),
                body: Some(body.into()),
                pull_request: None,
            };
            issues.push(FakeIssue {
                repo: repo.into(),
                issue: issue.clone(),
                title: title.into(),
                labels: labels.to_vec(),
                open: true,
            });
            Ok(issue)
        }
        fn comment_issue(&self, repo: &str, number: u64, body: &str) -> Result<(), String> {
            self.comments.lock().map_err(|e| e.to_string())?.push((
                repo.into(),
                number,
                body.into(),
            ));
            Ok(())
        }
    }

    impl GitHubWrite for std::sync::Arc<FakeGitHub> {
        fn has_token(&self) -> bool {
            self.as_ref().has_token()
        }
        fn find_draft_release(&self, repo: &str, tag: &str) -> Result<Option<Release>, String> {
            self.as_ref().find_draft_release(repo, tag)
        }
        fn create_draft_release(
            &self,
            repo: &str,
            tag: &str,
            name: &str,
            body: &str,
        ) -> Result<Release, String> {
            self.as_ref().create_draft_release(repo, tag, name, body)
        }
        fn delete_asset(&self, repo: &str, asset_id: u64) -> Result<(), String> {
            self.as_ref().delete_asset(repo, asset_id)
        }
        fn upload_asset(
            &self,
            repo: &str,
            release_id: u64,
            name: &str,
            content_type: &str,
            bytes: &[u8],
        ) -> Result<ReleaseAsset, String> {
            self.as_ref()
                .upload_asset(repo, release_id, name, content_type, bytes)
        }
        fn ensure_label(&self, repo: &str, name: &str, c: &str, d: &str) -> Result<(), String> {
            self.as_ref().ensure_label(repo, name, c, d)
        }
        fn open_issues(&self, repo: &str, label: &str) -> Result<Vec<Issue>, String> {
            self.as_ref().open_issues(repo, label)
        }
        fn create_issue(
            &self,
            repo: &str,
            title: &str,
            body: &str,
            labels: &[String],
        ) -> Result<Issue, String> {
            self.as_ref().create_issue(repo, title, body, labels)
        }
        fn comment_issue(&self, repo: &str, number: u64, body: &str) -> Result<(), String> {
            self.as_ref().comment_issue(repo, number, body)
        }
    }

    /// Lets a test keep publishing releases after the manager took its source.
    impl ReleaseSource for std::sync::Arc<FakeSource> {
        fn list_releases(&self, repo: &str) -> Result<Vec<Release>, String> {
            self.as_ref().list_releases(repo)
        }
        fn download(
            &self,
            repo: &str,
            asset: &ReleaseAsset,
            out: &mut dyn Write,
            max_bytes: u64,
        ) -> Result<u64, String> {
            self.as_ref().download(repo, asset, out, max_bytes)
        }
    }

    impl ReleaseSource for FakeSource {
        fn list_releases(&self, _repo: &str) -> Result<Vec<Release>, String> {
            Ok(self.releases.lock().map_err(|e| e.to_string())?.clone())
        }
        fn download(
            &self,
            _repo: &str,
            asset: &ReleaseAsset,
            out: &mut dyn Write,
            max_bytes: u64,
        ) -> Result<u64, String> {
            self.downloads
                .lock()
                .map_err(|e| e.to_string())?
                .push(asset.name.clone());
            let bytes = self
                .blobs
                .lock()
                .map_err(|e| e.to_string())?
                .get(&asset.id)
                .cloned()
                .ok_or("no such asset")?;
            copy_limited(&mut bytes.as_slice(), out, max_bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::sync::Mutex;

    fn rel(tag: &str, pre: bool, draft: bool, published: &str, manifest: bool) -> Release {
        let mut assets = vec![ReleaseAsset {
            id: 1,
            name: "x.exe".into(),
            size: 1,
        }];
        if manifest {
            assets.push(ReleaseAsset {
                id: 2,
                name: "bot.json".into(),
                size: 1,
            });
        }
        Release {
            id: 0,
            tag_name: tag.into(),
            draft,
            prerelease: pre,
            published_at: Some(published.into()),
            assets,
        }
    }

    #[test]
    fn channel_follows_the_prerelease_flag_not_the_version_string() {
        let releases = vec![
            rel("v0.4.0", false, true, "2026-12-09T00:00:00Z", true), // draft: never
            rel("v0.3.1", false, false, "2026-12-08T00:00:00Z", false), // no bot.json: never
            // A beta-looking tag that the user promoted (prerelease=false) is stable.
            rel("v0.3.0-beta.2", false, false, "2026-12-07T00:00:00Z", true),
            // A plain version still marked pre-release is beta only.
            rel("v0.2.9", true, false, "2026-12-07T12:00:00Z", true),
            rel("v0.2.0", false, false, "2026-12-01T00:00:00Z", true),
        ];
        let stable = select_release(&releases, Channel::Stable).expect("stable");
        assert_eq!(stable.tag_name, "v0.3.0-beta.2");
        let beta = select_release(&releases, Channel::Beta).expect("beta");
        assert_eq!(beta.tag_name, "v0.2.9");
        let only_beta = vec![rel(
            "v0.2.0-beta.1",
            true,
            false,
            "2026-12-06T00:00:00Z",
            true,
        )];
        assert!(select_release(&only_beta, Channel::Stable).is_none());
        assert_eq!(
            select_release(&only_beta, Channel::Beta).map(|r| r.tag_name.as_str()),
            Some("v0.2.0-beta.1")
        );
    }

    #[test]
    fn copy_limited_rejects_oversized_bodies() {
        let mut out = Vec::new();
        assert_eq!(copy_limited(&mut &b"abc"[..], &mut out, 3), Ok(3));
        assert!(copy_limited(&mut &b"abcd"[..], &mut Vec::new(), 3).is_err());
    }

    type Route = (String, String, Vec<(String, String)>, Vec<u8>);

    /// HTTP/1.1 stub: answers by request path and records every request head. `BASE` in a
    /// header value is replaced with the stub's own URL (for redirects).
    fn stub_server(mut routes: Vec<Route>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        for r in &mut routes {
            for h in &mut r.2 {
                h.1 = h.1.replace("BASE", &base);
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                log.lock().expect("lock").push(request);
                let (status, headers, body) = routes
                    .iter()
                    .find(|(p, _, _, _)| *p == path)
                    .map(|(_, s, h, b)| (s.clone(), h.clone(), b.clone()))
                    .unwrap_or(("404 Not Found".into(), vec![], b"{}".to_vec()));
                let mut resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (base, seen)
    }

    #[test]
    fn github_client_lists_and_downloads_without_leaking_the_token() {
        let releases = br#"[{"tag_name":"v0.2.0-beta.1","draft":false,"prerelease":true,
            "published_at":"2026-12-06T00:00:00Z","assets":[{"id":7,"name":"bot.json","size":5,"url":"x"}]}]"#;
        let (base, seen) = stub_server(vec![
            (
                "/repos/o/r/releases?per_page=50".into(),
                "200 OK".into(),
                vec![],
                releases.to_vec(),
            ),
            (
                "/repos/o/r/releases/assets/7".into(),
                "302 Found".into(),
                vec![("Location".into(), "BASE/storage/bot.json?sig=1".into())],
                vec![],
            ),
            (
                "/storage/bot.json?sig=1".into(),
                "200 OK".into(),
                vec![],
                b"hello".to_vec(),
            ),
        ]);
        let token = "ghp_secret_token_value";
        let client = GitHubClient::new(&base, Some(token.into())).expect("client");
        assert!(!format!("{client:?}").contains(token));
        let list = client.list_releases("o/r").expect("list");
        assert_eq!(list[0].tag_name, "v0.2.0-beta.1");
        assert!(list[0].prerelease);
        let mut out = Vec::new();
        assert_eq!(
            client.download("o/r", &list[0].assets[0], &mut out, 5),
            Ok(5)
        );
        assert_eq!(out, b"hello");
        let requests: Vec<String> = seen
            .lock()
            .expect("lock")
            .iter()
            .map(|r| r.to_ascii_lowercase())
            .collect();
        assert_eq!(requests.len(), 3);
        let auth = |r: &String| r.contains(&format!("authorization: bearer {token}"));
        assert!(
            auth(&requests[0]) && auth(&requests[1]),
            "API calls carry the token"
        );
        assert!(
            !auth(&requests[2]),
            "the storage redirect must not get the token"
        );
        assert!(requests[0].contains("user-agent: bot-manager/"));
        assert!(requests[1].contains("accept: application/octet-stream"));

        let err = client.list_releases("o/missing").expect_err("404");
        assert!(err.contains("404") && !err.contains(token), "{err}");
        let err = client
            .download("o/r", &list[0].assets[0], &mut Vec::new(), 3)
            .expect_err("too big");
        assert!(err.contains("larger"), "{err}");
    }

    #[test]
    fn upload_hosts_and_query_values() {
        assert_eq!(
            upload_base("https://api.github.com"),
            "https://uploads.github.com"
        );
        assert_eq!(
            upload_base("https://ghe.example.com/api/v3/"),
            "https://ghe.example.com/api/uploads"
        );
        assert_eq!(upload_base("http://127.0.0.1:9"), "http://127.0.0.1:9");
        assert_eq!(query_value("bot-failure"), "bot-failure");
        assert_eq!(query_value("a b,c&d"), "a%20b%2Cc%26d");
    }

    #[test]
    fn github_client_write_calls() {
        use crate::util::testutil::http_stub;
        let (base, seen) = http_stub(Box::new(|r| {
            let path = r.path.as_str();
            match (r.method.as_str(), path) {
                ("GET", p) if p.starts_with("/repos/o/r/releases?per_page=100&page=1") => (
                    200,
                    r#"[{"id":1,"tag_name":"v1","draft":false},{"id":9,"tag_name":"diagnostics","draft":true,"assets":[{"id":5,"name":"old.zip","size":3}]}]"#.into(),
                ),
                ("POST", "/repos/o/r/releases") => (
                    201,
                    r#"{"id":10,"tag_name":"diagnostics","draft":true,"prerelease":true,"assets":[]}"#.into(),
                ),
                ("POST", p) if p.starts_with("/repos/o/r/releases/10/assets?name=") => (
                    201,
                    format!(r#"{{"id":77,"name":"b-r 1.zip","size":{}}}"#, r.body.len()),
                ),
                ("DELETE", "/repos/o/r/releases/assets/5") => (204, String::new()),
                ("DELETE", "/repos/o/r/releases/assets/6") => (404, "{}".into()),
                ("POST", "/repos/o/r/labels") if r.body.windows(8).any(|w| w == b"existing") => {
                    (422, r#"{"message":"Validation Failed"}"#.into())
                }
                ("POST", "/repos/o/r/labels") if r.body.windows(6).any(|w| w == b"broken") => {
                    (500, "{}".into())
                }
                ("POST", "/repos/o/r/labels") => (201, "{}".into()),
                ("GET", p) if p.starts_with("/repos/o/r/issues?state=open&labels=bot-failure") => (
                    200,
                    r#"[{"number":3,"html_url":"u3","body":"x"},{"number":4,"body":null,"pull_request":{"url":"p"}}]"#.into(),
                ),
                ("POST", "/repos/o/r/issues") => {
                    (201, r#"{"number":8,"html_url":"https://x/8","body":"b"}"#.into())
                }
                ("POST", "/repos/o/r/issues/8/comments") => (201, r#"{"id":1}"#.into()),
                _ => (404, r#"{"message":"Not Found"}"#.into()),
            }
        }));
        let token = "ghp_secret_token_value_for_writes";
        let c = GitHubClient::new(&base, Some(token.into())).expect("client");
        assert!(c.has_token());
        let d = c
            .find_draft_release("o/r", "diagnostics")
            .expect("find")
            .expect("draft");
        assert_eq!((d.id, d.assets[0].id), (9, 5));
        assert_eq!(c.find_draft_release("o/r", "nope"), Ok(None));
        let created = c
            .create_draft_release("o/r", "diagnostics", "Diag", "body")
            .expect("create");
        assert!(created.draft && created.id == 10);
        let asset = c
            .upload_asset("o/r", 10, "b-r 1.zip", "application/zip", b"PK\x05\x06zip")
            .expect("upload");
        assert_eq!((asset.id, asset.size), (77, 7));
        assert_eq!(c.delete_asset("o/r", 5), Ok(()));
        assert_eq!(c.delete_asset("o/r", 6), Ok(()), "already gone is fine");
        assert_eq!(c.ensure_label("o/r", "new", "d73a4a", "d"), Ok(()));
        assert_eq!(c.ensure_label("o/r", "existing", "d73a4a", "d"), Ok(()));
        assert!(c
            .ensure_label("o/r", "broken", "d73a4a", "d")
            .expect_err("500")
            .contains("500"));
        let open = c.open_issues("o/r", "bot-failure").expect("issues");
        assert_eq!(open.len(), 1, "pull requests are not issues");
        assert_eq!(open[0].number, 3);
        let issue = c
            .create_issue("o/r", "t", "b", &["bot-failure".to_string()])
            .expect("issue");
        assert_eq!(issue.number, 8);
        assert_eq!(c.comment_issue("o/r", 8, "again"), Ok(()));
        let err = c.comment_issue("o/r", 99, "x").expect_err("404");
        assert!(err.contains("404") && !err.contains(token), "{err}");

        let reqs = seen.lock().expect("lock").clone();
        let find = |m: &str, p: &str| {
            reqs.iter()
                .find(|r| r.method == m && r.path.starts_with(p))
                .unwrap_or_else(|| panic!("{m} {p}"))
                .clone()
        };
        let draft = find("POST", "/repos/o/r/releases");
        let body: serde_json::Value = serde_json::from_slice(&draft.body).expect("json");
        assert_eq!(body["draft"], true);
        assert_eq!(body["prerelease"], true);
        assert_eq!(body["tag_name"], "diagnostics");
        let up = find("POST", "/repos/o/r/releases/10/assets");
        assert_eq!(up.path, "/repos/o/r/releases/10/assets?name=b-r%201.zip");
        assert!(up.head.contains("content-type: application/zip"));
        assert_eq!(up.body, b"PK\x05\x06zip");
        let issue_req = find("POST", "/repos/o/r/issues");
        let body: serde_json::Value = serde_json::from_slice(&issue_req.body).expect("json");
        assert_eq!(body["labels"][0], "bot-failure");
        for r in &reqs {
            assert!(
                r.head.contains(&format!(
                    "authorization: bearer {}",
                    token.to_ascii_lowercase()
                )),
                "{} {} carries the token to the GitHub host",
                r.method,
                r.path
            );
            assert!(r.head.contains("x-github-api-version: 2022-11-28"));
            assert!(
                !r.body.windows(token.len()).any(|w| w == token.as_bytes()),
                "the token is never in a request body"
            );
        }
    }
}
