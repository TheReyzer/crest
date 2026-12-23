//! Calendar: events from ICS links (read-only) and CalDAV accounts (read/write where privileged), for a window
//! from two months back to about three months ahead (DAYS_BACK, DAYS_AHEAD). Secrets live in the OS secret store as
//! `calendar.<source id>`; settings only hold non-secret metadata.
//! Errors: no-key, bad-url, auth, read-only, conflict, not-found, offline, too-large, parse, no-calendars, failed.

mod caldav;
mod ics;
mod recur;
mod windows_zones;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use jiff::Timestamp;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, State};

use crate::http::Shared;
use crate::{net_error, now_ms};

pub use ics::Event;

/// Fresh enough for a normal poll, and the least time between two forced refreshes.
const CACHE: Duration = Duration::from_secs(10 * 60);
const MIN_FORCED: Duration = Duration::from_secs(20);
const MAX_SOURCES: usize = 20;
const MAX_ICS_BYTES: usize = 20 * 1024 * 1024;
/// One source, all its requests included: a CalDAV account makes several, each with its own timeout, and the cache
/// stays locked while the sources are fetched.
const SOURCE_DEADLINE: Duration = Duration::from_secs(30);
// Two months back and about three ahead. The month view can go further, where it has only the events made in Crest.
const DAYS_BACK: i64 = 62;
const DAYS_AHEAD: i64 = 100;
const CACHE_FILE: &str = "calendar-cache.json";

/// One source from the settings. `url` and `user` are only set for CalDAV (an ICS link is a secret).
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    id: String,
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    user: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    color: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarInfo {
    pub id: String,
    pub source: String,
    pub name: String,
    /// `#rrggbb`, from the server or the source's colour.
    pub color: String,
    /// True when Crest can create events in this calendar (writable CalDAV calendar).
    #[serde(default)]
    pub writable: bool,
}

/// Server-side target and optimistic-concurrency metadata for one editable remote event.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventTarget {
    target: String,
    #[serde(default)]
    etag: String,
}

/// A source's last good fetch; `key` changes with its address, user or secret, so an edited source never shows old data.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    key: String,
    fetched_at: u64,
    calendars: Vec<CalendarInfo>,
    events: Vec<Event>,
    /// Crest calendar id -> remote CalDAV collection URL. Kept server-side only.
    #[serde(default)]
    targets: HashMap<String, String>,
    /// Crest event id -> remote editable target + etag. Kept server-side only.
    #[serde(default)]
    edit_targets: HashMap<String, EventTarget>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    id: String,
    error: Option<String>,
    /// When its shown events were fetched (null: never).
    fetched_at: Option<u64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarData {
    calendars: Vec<CalendarInfo>,
    events: Vec<Event>,
    sources: Vec<SourceStatus>,
    fetched_at: u64,
}

#[derive(Default)]
struct Cache {
    loaded: bool,
    entries: HashMap<String, Entry>,
    last: Option<(String, Instant, CalendarData)>,
}

/// Input from the notch to create a remote event in a connected writable CalDAV calendar.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewEvent {
    source: Source,
    calendar_id: String,
    title: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    color: String,
    start: i64,
    end: i64,
    all_day: bool,
    /// Stable per-draft UID reused across CalDAV retries so a timeout never duplicates an event.
    #[serde(default)]
    client_uid: Option<String>,
}

/// Diff-only time update for `UpdateEvent`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventWhenPatch {
    start: i64,
    end: i64,
    all_day: bool,
}

/// Diff-only input from the notch to edit an existing remote event in a connected CalDAV calendar.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateEvent {
    source: Source,
    calendar_id: String,
    event_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    location: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    when: Option<EventWhenPatch>,
}

/// Input from the notch to delete an existing remote event in a connected CalDAV calendar.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteEvent {
    source: Source,
    event_id: String,
}

/// Held across a fetch, so two calls never fetch the same sources at once.
#[derive(Default)]
pub struct CalendarState(tokio::sync::Mutex<Cache>);

/// The body as text, at most `max` bytes. Content-Length is missing on chunked replies, so the bytes are counted as
/// they arrive instead of buffering a huge reply first.
async fn read_capped(mut r: reqwest::Response, max: usize) -> Result<String, String> {
    if r.content_length().is_some_and(|n| n as usize > max) {
        return Err("too-large".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(net_error)? {
        if body.len() + chunk.len() > max {
            return Err("too-large".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn check_status(status: reqwest::StatusCode) -> Result<(), String> {
    match status.as_u16() {
        200..=299 => Ok(()),
        401 | 403 => Err("auth".into()),
        404 | 410 => Err("not-found".into()),
        _ => Err("failed".into()),
    }
}

/// Source ids are generated by the settings: short lowercase letters and digits (they also name the secret).
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 24 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Safe CalDAV UID supplied by the client draft so retries reuse the same resource URL.
fn valid_client_uid(uid: &str) -> bool {
    !uid.is_empty() && uid.len() <= 64 && uid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `webcal://` and `webcals://` are https; only https is fetched (the password and the secret link travel in it), or
/// plain http to this computer.
fn web_url(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    let fixed = if let Some(rest) = lower.strip_prefix("webcals://").or(lower.strip_prefix("webcal://")) {
        format!("https://{}", &raw[raw.len() - rest.len()..])
    } else if !raw.contains("://") {
        format!("https://{raw}")
    } else {
        raw.to_string()
    };
    let url = Url::parse(&fixed).map_err(|_| "bad-url".to_string())?;
    let ok = match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    };
    if !ok {
        return Err("bad-url".into());
    }
    Ok(url)
}

fn hash<S: AsRef<str>>(parts: impl IntoIterator<Item = S>) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_ref().as_bytes());
        h.update([0]);
    }
    h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The window in UTC: local midnight DAYS_BACK days ago to local midnight DAYS_AHEAD days ahead.
fn window(local: &TimeZone) -> (Timestamp, Timestamp) {
    let today = local.to_datetime(Timestamp::now()).date();
    let at = |days: i64| {
        recur::add_days(today, days)
            .and_then(|d| local.to_ambiguous_timestamp(d.to_datetime(jiff::civil::Time::midnight())).compatible().ok())
            .unwrap_or_else(Timestamp::now)
    };
    (at(-DAYS_BACK), at(DAYS_AHEAD))
}

fn cache_path(app: &AppHandle) -> Option<PathBuf> {
    crate::portable::app_data_dir(app).ok().map(|d| d.join(CACHE_FILE))
}

/// CalDAV follows redirects itself (caldav.rs), keeping PROPFIND and REPORT as they are.
fn client(follow_redirects: bool) -> Result<reqwest::Client, String> {
    static FOLLOWING: Shared = Shared::new(|| builder(reqwest::redirect::Policy::limited(5)));
    static NOT_FOLLOWING: Shared = Shared::new(|| builder(reqwest::redirect::Policy::none()));
    fn builder(policy: reqwest::redirect::Policy) -> reqwest::ClientBuilder {
        reqwest::Client::builder().timeout(Duration::from_secs(20)).user_agent("Crest").redirect(policy)
    }
    let client = if follow_redirects { &FOLLOWING } else { &NOT_FOLLOWING };
    client.get().map_err(|_| "failed".to_string())
}

/// Fetches one source; `key` is its fingerprint for the cache.
async fn fetch(src: &Source, secret: &str, key: &str, local: &TimeZone, (from, to): (Timestamp, Timestamp)) -> Result<Entry, String> {
    let own_color = ics::hex_color(&src.color).unwrap_or_default();
    let mut calendars = vec![];
    let mut events = vec![];
    let mut targets = HashMap::new();
    let mut edit_targets = HashMap::new();
    let client = &client(src.kind == "ics")?;
    if src.kind == "ics" {
        let url = web_url(secret)?;
        let r = client.get(url.clone()).header("Accept", "text/calendar, */*").send().await.map_err(net_error)?;
        check_status(r.status())?;
        let text = read_capped(r, MAX_ICS_BYTES).await?;
        let (meta, list) = ics::events(&[&text], &src.id, from, to, local).ok_or("parse")?;
        let name = [src.name.trim(), meta.name.as_str(), url.host_str().unwrap_or("")].into_iter().find(|n| !n.is_empty()).unwrap_or("").to_string();
        let color = if own_color.is_empty() { meta.color } else { own_color };
        calendars.push(CalendarInfo { id: src.id.clone(), source: src.id.clone(), name, color, writable: false });
        events = list;
    } else {
        let url = web_url(&src.url)?;
        let auth = caldav::Auth { user: src.user.trim(), pass: secret };
        let fmt = |t: Timestamp| t.strftime("%Y%m%dT%H%M%SZ").to_string();
        let mut failed = None;
        for cal in caldav::discover(client, &url, &auth).await? {
            let id = format!("{}/{}", src.id, hash([cal.href.as_str()]));
            match caldav::events(client, &cal.href, &auth, &fmt(from), &fmt(to)).await {
                Ok(items) => {
                    let mut cal_events: Vec<Event> = Vec::new();
                    let mut parsed_any = items.is_empty();
                    for (href, etag, text) in items {
                        if let Some((_, mut list)) = ics::events(&[text.as_str()], &id, from, to, local) {
                            parsed_any = true;
                            if cal.writable && list.len() == 1 && caldav::is_single_editable_ics(&text) {
                                if let Some(u) = href {
                                    list[0].editable = true;
                                    edit_targets.insert(list[0].id.clone(), EventTarget { target: u.to_string(), etag });
                                }
                            }
                            cal_events.extend(list);
                        }
                    }
                    if !parsed_any {
                        failed.get_or_insert_with(|| "parse".to_string());
                        continue;
                    }
                    targets.insert(id.clone(), cal.href.to_string());
                    calendars.push(CalendarInfo { id, source: src.id.clone(), name: cal.name, color: if cal.color.is_empty() { own_color.clone() } else { cal.color }, writable: cal.writable });
                    events.extend(cal_events);
                }
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        if let (true, Some(e)) = (calendars.is_empty(), failed) {
            return Err(e);
        }
    }
    Ok(Entry { key: key.to_string(), fetched_at: now_ms(), calendars, events, targets, edit_targets })
}

/// Events of every source for the agenda. `force` skips the ten minutes' cache (but not the last 20 seconds').
#[tauri::command]
pub async fn calendar_fetch(app: AppHandle, sources: Vec<Source>, force: bool, state: State<'_, CalendarState>) -> Result<CalendarData, String> {
    if sources.len() > MAX_SOURCES || sources.iter().any(|s| !valid_id(&s.id) || !matches!(s.kind.as_str(), "ics" | "caldav")) {
        return Err("failed".into());
    }
    let mut cache = state.0.lock().await;
    let path = cache_path(&app);
    if !cache.loaded {
        cache.loaded = true;
        cache.entries = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    }
    let keyed: Vec<(Source, Option<String>, String)> = sources
        .into_iter()
        .map(|s| {
            let secret = crate::secrets::read(&format!("calendar.{}", s.id));
            let key = hash([s.kind.as_str(), s.url.trim(), s.user.trim(), secret.as_deref().unwrap_or("")]);
            (s, secret, key)
        })
        .collect();
    let sig = hash(keyed.iter().map(|(s, _, k)| format!("{}:{k}:{}:{}", s.id, s.name, s.color)));
    if let Some((last_sig, at, data)) = &cache.last {
        if *last_sig == sig && at.elapsed() < if force { MIN_FORCED } else { CACHE } {
            return Ok(data.clone());
        }
    }
    let local = TimeZone::system();
    let span = window(&local);
    let mut statuses = vec![];
    let mut entries: HashMap<String, Entry> = HashMap::new();
    for (src, secret, key) in &keyed {
        let cached = cache.entries.get(&src.id).filter(|e| e.key == *key).cloned();
        let result = match secret {
            None => Err("no-key".to_string()),
            Some(secret) => tokio::time::timeout(SOURCE_DEADLINE, fetch(src, secret, key, &local, span))
                .await
                .unwrap_or_else(|_| Err("offline".into())),
        };
        let (entry, error) = match result {
            Ok(e) => (Some(e), None),
            Err(e) => (cached, Some(e)),
        };
        statuses.push(SourceStatus { id: src.id.clone(), error, fetched_at: entry.as_ref().map(|e| e.fetched_at) });
        if let Some(mut e) = entry {
            if src.kind == "ics" {
                for c in &mut e.calendars {
                    if !src.name.trim().is_empty() {
                        c.name = src.name.trim().to_string();
                    }
                    if let Some(color) = ics::hex_color(&src.color) {
                        c.color = color;
                    }
                }
            }
            entries.insert(src.id.clone(), e);
        }
    }
    cache.entries = entries;
    if let Some(p) = &path {
        if cache.entries.is_empty() {
            let _ = std::fs::remove_file(p);
        } else if let Ok(json) = serde_json::to_vec(&cache.entries) {
            let p = p.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = p.parent().map(std::fs::create_dir_all);
                crate::write_atomic(&p, &json)
            })
            .await;
        }
    }
    let from_ms = span.0.as_millisecond();
    let order: HashMap<&str, usize> = keyed.iter().enumerate().map(|(i, (s, _, _))| (s.id.as_str(), i)).collect();
    let mut list: Vec<&Entry> = cache.entries.values().collect();
    list.sort_by_key(|e| e.calendars.first().and_then(|c| order.get(c.source.as_str())).copied().unwrap_or(usize::MAX));
    let mut events: Vec<Event> = list.iter().flat_map(|e| e.events.iter().filter(|ev| ev.end > from_ms || ev.start >= from_ms).cloned()).collect();
    events.sort_by_key(|e| (e.start, e.end));
    let data = CalendarData { calendars: list.iter().flat_map(|e| e.calendars.clone()).collect(), events, sources: statuses, fetched_at: now_ms() };
    cache.last = Some((sig, Instant::now(), data.clone()));
    Ok(data)
}

/// Creates a new event in a connected writable CalDAV calendar and records it in the local cache.
#[tauri::command]
pub async fn calendar_create_event(app: AppHandle, input: NewEvent, state: State<'_, CalendarState>) -> Result<Event, String> {
    if !valid_id(&input.source.id) || input.source.kind != "caldav" {
        return Err("failed".into());
    }
    let title = input.title.trim();
    let location = input.location.trim();
    let description = input.description.trim();
    let color = ics::hex_color(&input.color).unwrap_or_default();
    if title.is_empty() || title.chars().count() > 500 || location.chars().count() > 500 || description.chars().count() > 4000 || input.end < input.start {
        return Err("failed".into());
    }
    let secret = crate::secrets::read(&format!("calendar.{}", input.source.id)).ok_or_else(|| "no-key".to_string())?;
    let local = TimeZone::system();

    let mut cache = state.0.lock().await;
    let path = cache_path(&app);
    if !cache.loaded {
        cache.loaded = true;
        cache.entries = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    }
    let mut target = cache.entries.get(&input.source.id).and_then(|e| e.targets.get(&input.calendar_id)).cloned();

    let http = client(false)?;
    let auth = caldav::Auth { user: input.source.user.trim(), pass: &secret };
    if target.is_none() {
        let root = web_url(&input.source.url)?;
        for cal in caldav::discover(&http, &root, &auth).await? {
            let id = format!("{}/{}", input.source.id, hash([cal.href.as_str()]));
            if id == input.calendar_id {
                if !cal.writable {
                    return Err("read-only".into());
                }
                target = Some(cal.href.to_string());
                break;
            }
        }
    } else if cache.entries.get(&input.source.id).and_then(|e| e.calendars.iter().find(|c| c.id == input.calendar_id)).is_some_and(|c| !c.writable) {
        return Err("read-only".into());
    }
    let cal_url = Url::parse(&target.ok_or_else(|| "not-found".to_string())?).map_err(|_| "bad-url".to_string())?;
    let uid = match input.client_uid.as_deref().map(str::trim).filter(|u| valid_client_uid(u)) {
        Some(u) => u.to_string(),
        None => format!("crest-{}", crate::trading::sign::random_hex(12)?),
    };
    let now = now_ms() as i64;
    let ics_body = caldav::build_vevent_ics(&uid, title, location, description, &color, input.start, input.end, input.all_day, now, &local)?;
    let (created_url, etag) = tokio::time::timeout(SOURCE_DEADLINE, caldav::put_event(&http, &cal_url, &auth, &uid, &ics_body))
        .await
        .unwrap_or_else(|_| Err("offline".into()))?;
    let end = if input.all_day && input.end <= input.start { input.start + 86_400_000 } else { input.end };
    let created = Event {
        id: format!("{}/{uid}@{}", input.calendar_id, input.start / 1000),
        calendar: input.calendar_id.clone(),
        title: title.to_string(),
        location: location.to_string(),
        url: String::new(),
        description: description.to_string(),
        start: input.start,
        end,
        all_day: input.all_day,
        color: color.clone(),
        editable: true,
        description_truncated: false,
    };
    let ev_target = EventTarget { target: created_url.to_string(), etag };

    if let Some(entry) = cache.entries.get_mut(&input.source.id) {
        entry.edit_targets.insert(created.id.clone(), ev_target);
        entry.events.push(created.clone());
        entry.events.sort_by_key(|e| (e.start, e.end));
    }
    cache.last = None;
    if let Some(p) = &path {
        if let Ok(json) = serde_json::to_vec(&cache.entries) {
            let p = p.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = p.parent().map(std::fs::create_dir_all);
                crate::write_atomic(&p, &json)
            })
            .await;
        }
    }
    Ok(created)
}

/// Edits only the changed fields of an existing CalDAV event using its stored etag (`If-Match`).
#[tauri::command]
pub async fn calendar_update_event(app: AppHandle, input: UpdateEvent, state: State<'_, CalendarState>) -> Result<Event, String> {
    if !valid_id(&input.source.id) || input.source.kind != "caldav" {
        return Err("failed".into());
    }
    let title = input.title.as_deref().map(str::trim);
    let location = input.location.as_deref().map(str::trim);
    let description = input.description.as_deref().map(str::trim);
    let color = input.color.as_deref().map(|c| ics::hex_color(c).unwrap_or_default());
    if title.is_some_and(|t| t.is_empty() || t.chars().count() > 500)
        || location.is_some_and(|l| l.chars().count() > 500)
        || description.is_some_and(|d| d.chars().count() > 4000)
        || input.when.as_ref().is_some_and(|w| w.end < w.start)
    {
        return Err("failed".into());
    }
    let secret = crate::secrets::read(&format!("calendar.{}", input.source.id)).ok_or_else(|| "no-key".to_string())?;
    let local = TimeZone::system();

    let mut cache = state.0.lock().await;
    let path = cache_path(&app);
    if !cache.loaded {
        cache.loaded = true;
        cache.entries = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    }
    let ev_target = cache.entries.get(&input.source.id).and_then(|e| e.edit_targets.get(&input.event_id)).cloned().ok_or_else(|| "read-only".to_string())?;

    // If nothing changed, return the cached event without touching the server.
    if title.is_none() && location.is_none() && description.is_none() && color.is_none() && input.when.is_none() {
        if let Some(ev) = cache.entries.get(&input.source.id).and_then(|e| e.events.iter().find(|x| x.id == input.event_id)).cloned() {
            return Ok(ev);
        }
    }

    let http = client(false)?;
    let auth = caldav::Auth { user: input.source.user.trim(), pass: &secret };
    let event_url = Url::parse(&ev_target.target).map_err(|_| "bad-url".to_string())?;
    let now = now_ms() as i64;
    let patch = caldav::Patch {
        title,
        location,
        description,
        color: color.as_deref(),
        when: input.when.as_ref().map(|w| (w.start, w.end, w.all_day)),
    };
    let (patched, next_etag) = tokio::time::timeout(
        SOURCE_DEADLINE,
        caldav::update_event(&http, &event_url, &auth, &ev_target.etag, &patch, now, &local),
    )
    .await
    .unwrap_or_else(|_| Err("offline".into()))?;
    let (from, to) = window(&local);
    let mut updated = ics::events(&[patched.as_str()], &input.calendar_id, from, to, &local)
        .and_then(|(_, mut list)| list.pop())
        .ok_or_else(|| "parse".to_string())?;
    updated.editable = true;
    let next_target = EventTarget { target: ev_target.target, etag: next_etag };

    if let Some(entry) = cache.entries.get_mut(&input.source.id) {
        entry.events.retain(|e| e.id != input.event_id && e.id != updated.id);
        entry.edit_targets.remove(&input.event_id);
        entry.edit_targets.insert(updated.id.clone(), next_target);
        entry.events.push(updated.clone());
        entry.events.sort_by_key(|e| (e.start, e.end));
    }
    cache.last = None;
    if let Some(p) = &path {
        if let Ok(json) = serde_json::to_vec(&cache.entries) {
            let p = p.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = p.parent().map(std::fs::create_dir_all);
                crate::write_atomic(&p, &json)
            })
            .await;
        }
    }
    Ok(updated)
}

/// Deletes an existing event from a connected CalDAV calendar with `If-Match` and removes it from the local cache.
#[tauri::command]
pub async fn calendar_delete_event(app: AppHandle, input: DeleteEvent, state: State<'_, CalendarState>) -> Result<(), String> {
    if !valid_id(&input.source.id) || input.source.kind != "caldav" {
        return Err("failed".into());
    }
    let secret = crate::secrets::read(&format!("calendar.{}", input.source.id)).ok_or_else(|| "no-key".to_string())?;

    let mut cache = state.0.lock().await;
    let path = cache_path(&app);
    if !cache.loaded {
        cache.loaded = true;
        cache.entries = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    }
    let ev_target = cache.entries.get(&input.source.id).and_then(|e| e.edit_targets.get(&input.event_id)).cloned().ok_or_else(|| "read-only".to_string())?;

    let http = client(false)?;
    let auth = caldav::Auth { user: input.source.user.trim(), pass: &secret };
    let event_url = Url::parse(&ev_target.target).map_err(|_| "bad-url".to_string())?;
    tokio::time::timeout(SOURCE_DEADLINE, caldav::delete_event(&http, &event_url, &auth, &ev_target.etag))
        .await
        .unwrap_or_else(|_| Err("offline".into()))?;

    if let Some(entry) = cache.entries.get_mut(&input.source.id) {
        entry.events.retain(|e| e.id != input.event_id);
        entry.edit_targets.remove(&input.event_id);
    }
    cache.last = None;
    if let Some(p) = &path {
        if let Ok(json) = serde_json::to_vec(&cache.entries) {
            let p = p.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = p.parent().map(std::fs::create_dir_all);
                crate::write_atomic(&p, &json)
            })
            .await;
        }
    }
    Ok(())
}

/// An https link with a host and no user name, as parsed (and re-encoded) by Url.
fn https_link(raw: &str) -> Option<Url> {
    Url::parse(raw.trim()).ok().filter(|u| u.scheme() == "https" && u.host_str().is_some() && u.username().is_empty() && u.password().is_none())
}

/// Opens an event's meeting link in the default browser. Only https, so the page cannot start a program or open a file.
#[tauri::command(async)]
pub fn calendar_open_link(url: String) -> Result<(), String> {
    let url = https_link(&url).ok_or("bad-url")?;
    crate::open_url(url.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_links_open() {
        assert_eq!(https_link(" https://meet.google.com/abc-defg-hij ").unwrap().as_str(), "https://meet.google.com/abc-defg-hij");
        assert!(https_link("http://zoom.us/j/1").is_none());
        assert!(https_link("file:///C:/Windows/System32/cmd.exe").is_none());
        assert!(https_link("ms-settings:").is_none());
        assert!(https_link("https://user:pass@meet.google.com/abc").is_none());
    }

    #[test]
    fn webcal_turns_into_https_and_other_schemes_are_refused() {
        assert_eq!(web_url("webcal://cal.example/a.ics").unwrap().as_str(), "https://cal.example/a.ics");
        assert_eq!(web_url("caldav.icloud.com").unwrap().as_str(), "https://caldav.icloud.com/");
        assert!(web_url("http://127.0.0.1:5232/me/").is_ok());
        assert!(web_url("http://example.com/a.ics").is_err());
        assert!(web_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn validates_client_uid_for_caldav_retries() {
        assert!(valid_client_uid("crest-0123456789abcdef"));
        assert!(!valid_client_uid(""));
        assert!(!valid_client_uid("../evil"));
        assert!(!valid_client_uid("has space"));
    }
}
