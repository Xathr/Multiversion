//! The update check and download: a few HTTP requests, one after another.

use std::sync::Mutex;

use crate::http;
use crate::update::{self, Status};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where a downloaded update is saved, as the server admin sees it.
pub const UPDATE_FILE: &str = "plugins/data/multiversion/update/Multiversion.wasm";

static STATUS: Mutex<Status> = Mutex::new(Status::Off);
static FOLDER: Mutex<String> = Mutex::new(String::new());
static REQUESTED: Mutex<Option<Job>> = Mutex::new(None);

/// What the last check found.
pub fn status() -> Status {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
fn set_status(status: Status) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = status;
}
pub fn set_data_folder(folder: &str) {
    *FOLDER.lock().unwrap_or_else(|e| e.into_inner()) = folder.to_string();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Check,
    Download,
}

/// Asks the proxy to run `job` when it next has a moment. False if one is already waiting.
pub fn request(job: Job) -> bool {
    let mut slot = REQUESTED.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() {
        return false;
    }
    *slot = Some(job);
    true
}
pub fn take_request() -> Option<Job> {
    REQUESTED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// The Market refuses plugin files over 5 MB; leave room for that to grow.
const MAX_PLUGIN_BYTES: usize = 32 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

fn file_path() -> (String, String) {
    let dir = format!("{}/update", FOLDER.lock().unwrap_or_else(|e| e.into_inner()));
    let path = format!("{dir}/{}", update::ASSET);
    (dir, path)
}

fn finish(status: Status) -> Vec<String> {
    set_status(status.clone());
    lines(&status)
}

/// A failed download leaves the "newer version is out" status as it was.
fn download_failed(latest: String, why: &str) -> Vec<String> {
    set_status(Status::Available { latest, downloaded: None });
    let mut out = vec![crate::color::bad(&crate::i18n::console("update.console.download_failed", &[("error", why)]))];
    out.extend(lines(&status()));
    out
}

const USER_AGENT: &str = concat!("multiversion/", env!("CARGO_PKG_VERSION"), " (Pumpkin plugin)");

/// `GET url`, following redirects; the body may be at most `max_bytes` long.
async fn fetch(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let parsed = update::parse_url(&url)?;
        let reply = http::get(http::Get {
            https: parsed.https,
            authority: &parsed.authority,
            path: &parsed.path,
            headers: &[("user-agent", USER_AGENT), ("accept", "application/json, application/wasm, */*")],
            max_bytes,
            connect_timeout_ns: 4_000_000_000,
            response_timeout_ns: 8_000_000_000,
        })
        .await?;
        if matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = reply.location else { return Err(format!("HTTP {} without a Location header", reply.status)) };
            url = update::redirect_target(&parsed, &location)?;
            continue;
        }
        if reply.status != 200 {
            // The Market explains errors in a short line of text, such as "Plugin not found on Pumpkin Market".
            let why = std::str::from_utf8(&reply.body).ok().map(str::trim).filter(|t| !t.is_empty() && t.len() < 200 && !t.contains('<'));
            return Err(match why {
                Some(why) => format!("HTTP {} from {}: {why}", reply.status, parsed.authority),
                None => format!("HTTP {} from {}", reply.status, parsed.authority),
            });
        }
        return Ok(reply.body);
    }
    Err("too many redirects".into())
}

/// Runs `job` to the end and returns the lines for the console. A download uses the version
/// found by the last check.
pub async fn run(job: Job) -> Vec<String> {
    match job {
        Job::Check => match fetch(&update::check_url(VERSION), 64 * 1024).await {
            Err(e) => finish(Status::Failed(e)),
            Ok(body) => match update::parse_check(&body) {
                Ok(latest) if update::is_newer(&latest, VERSION) => {
                    // Keep "already downloaded" if this version was fetched before.
                    let downloaded = match status() {
                        Status::Available { latest: had, downloaded } if had == latest => downloaded,
                        _ => None,
                    };
                    finish(Status::Available { latest, downloaded })
                }
                Ok(latest) => finish(Status::Current { latest }),
                Err(e) => finish(Status::Failed(e)),
            },
        },
        Job::Download => {
            let latest = match status() {
                Status::Available { latest, .. } => latest,
                other => return [vec![crate::i18n::console("update.console.nothing", &[])], lines(&other)].concat(),
            };
            let key = match fetch(update::PUBLIC_KEY_URL, 4096).await.and_then(|body| update::parse_public_key(&body)) {
                Ok(key) => key,
                Err(e) => return download_failed(latest, &e),
            };
            let (dir, path) = file_path();
            if std::fs::read(&path).is_ok_and(|have| update::verify_download(&have, &key, &latest).is_ok()) {
                return finish(Status::Available { latest, downloaded: Some(UPDATE_FILE.into()) }); // already there
            }
            let body = match fetch(update::DOWNLOAD_URL, MAX_PLUGIN_BYTES).await {
                Ok(body) => body,
                Err(e) => return download_failed(latest, &e),
            };
            if let Err(e) = update::verify_download(&body, &key, &latest) {
                return download_failed(latest, &format!("{e}; nothing was saved"));
            }
            if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, body)) {
                return download_failed(latest, &format!("{UPDATE_FILE}: {e}"));
            }
            finish(Status::Available { latest, downloaded: Some(UPDATE_FILE.into()) })
        }
    }
}

/// The update status as console lines.
pub fn lines(status: &Status) -> Vec<String> {
    lines_in(&crate::i18n::console_language(), status)
}

/// The update status as lines in a player's language (`locale`), for chat.
pub fn lines_in(locale: &str, status: &Status) -> Vec<String> {
    use crate::color;
    let tr = |key: &str, values: &[(&str, &str)]| crate::i18n::text(locale, key, values);
    match status {
        Status::Off => vec![color::dim(&tr("update.console.off", &[]))],
        Status::Current { latest } => vec![format!("{} {}", color::good(&tr("update.console.current", &[("current", VERSION)])), color::dim(&tr("update.console.current_detail", &[("latest", latest)])))],
        Status::Failed(why) => vec![color::dim(&tr("update.console.failed", &[("error", why)]))],
        Status::Available { latest, downloaded } => {
            let mut out = vec![
                format!("{} {}", color::warn(&tr("update.console.available", &[("latest", latest)])), color::dim(&tr("update.console.available_detail", &[("current", VERSION)]))),
                format!("{} {}", color::dim(&tr("update.console.market", &[])), color::version(update::PAGE_URL)),
            ];
            out.push(match downloaded {
                Some(path) => format!("{} {}", color::good(&tr("update.console.downloaded", &[])), tr("update.console.downloaded_next", &[("path", path)])),
                None => color::dim(&tr("update.console.fetch_hint", &[])),
            });
            out
        }
    }
}
