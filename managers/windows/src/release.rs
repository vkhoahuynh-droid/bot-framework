//! GitHub Releases: listing, channel selection and asset downloads.

use crate::config::Channel;
use crate::manifest::MANIFEST_FILE;
use serde::Deserialize;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Release {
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

pub struct GitHubClient {
    api_base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl std::fmt::Debug for GitHubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubClient")
            .field("api_base", &self.api_base)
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
            token: token.filter(|t| !t.trim().is_empty()),
            agent,
        })
    }

    fn api(&self, path: &str, accept: &str) -> ureq::Request {
        let mut req = self
            .agent
            .get(&format!("{}{path}", self.api_base))
            .set("Accept", accept)
            .set("X-GitHub-Api-Version", "2022-11-28");
        if let Some(t) = &self.token {
            req = req.set("Authorization", &format!("Bearer {t}"));
        }
        req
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
            ureq::Error::Status(code, _) => format!("{what}: HTTP {code}"),
            ureq::Error::Transport(t) => format!("{what}: {}", t.kind()),
        }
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
            self.releases.lock().expect("lock").insert(
                0,
                Release {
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
}
