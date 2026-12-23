//! CalDAV (RFC 4791): find the account's calendars with PROPFIND (principal, calendar home, the calendars in it),
//! fetch the events of a time range with a REPORT calendar-query, and create/edit/delete events with PUT/DELETE
//! using etag preconditions (`If-Match`) and RFC 7986 CSS colour names.

use std::collections::HashMap;

use jiff::tz::TimeZone;
use jiff::Timestamp;
use quick_xml::events::Event;
use reqwest::{Method, Url};

pub struct Auth<'a> {
    pub user: &'a str,
    pub pass: &'a str,
}

pub struct Calendar {
    pub href: Url,
    pub name: String,
    pub color: String,
    pub writable: bool,
}

/// Diff-only patch for updating an existing CalDAV VEVENT without overwriting untouched properties.
#[derive(Default)]
pub struct Patch<'a> {
    pub title: Option<&'a str>,
    pub location: Option<&'a str>,
    pub description: Option<&'a str>,
    pub color: Option<&'a str>,
    pub when: Option<(i64, i64, bool)>,
}

const MAX_BYTES: usize = 20 * 1024 * 1024;

const PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:current-user-principal/><c:calendar-home-set/><d:resourcetype/><d:displayname/><d:current-user-privilege-set/></d:prop></d:propfind>"#;
const CALENDARS: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/"><d:prop><d:resourcetype/><d:displayname/><a:calendar-color/><c:supported-calendar-component-set/><d:current-user-privilege-set/></d:prop></d:propfind>"#;

/// One property of a response: its text, the hrefs inside it, the elements inside it and the `name` of any `comp` in it.
#[derive(Default, Debug)]
pub struct PropVal {
    pub text: String,
    pub hrefs: Vec<String>,
    pub children: Vec<String>,
    pub comps: Vec<String>,
}

#[derive(Default, Debug)]
pub struct Response {
    pub href: String,
    /// By local name; only properties from a propstat with status 200.
    pub props: HashMap<String, PropVal>,
}

impl Response {
    fn is_calendar(&self) -> bool {
        self.props.get("resourcetype").is_some_and(|p| p.children.iter().any(|c| c == "calendar"))
    }
    fn href_of(&self, prop: &str) -> Option<&str> {
        self.props.get(prop).and_then(|p| p.hrefs.first()).map(|s| s.as_str())
    }
    /// When the server returns RFC 3744 `current-user-privilege-set`, require `write`, `write-content` or `all`
    /// so shared read-only calendars are not offered as writable. When the server omits the property, allow writes
    /// (the server will still enforce permissions on PUT).
    fn is_writable(&self) -> bool {
        match self.props.get("current-user-privilege-set") {
            Some(p) => p.children.iter().any(|c| matches!(c.as_str(), "write" | "write-content" | "all")),
            None => true,
        }
    }
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => return None,
    })
}

/// A WebDAV multistatus body, namespaces ignored (every server prefixes them differently).
pub fn multistatus(xml: &str) -> Vec<Response> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<String> = vec![];
    let mut out = vec![];
    let mut cur: Option<Response> = None;
    let mut props: Vec<(String, PropVal)> = vec![];
    let mut status = String::new();
    let mut prop_depth: Option<usize> = None;
    let mut text = String::new();
    let open = |name: String, comp_name: Option<String>, stack: &mut Vec<String>, props: &mut Vec<(String, PropVal)>, prop_depth: &mut Option<usize>, cur: &mut Option<Response>, status: &mut String| {
        match name.as_str() {
            "response" => *cur = Some(Response::default()),
            "propstat" => {
                props.clear();
                status.clear();
            }
            "prop" if stack.last().is_some_and(|p| p == "propstat") => *prop_depth = Some(stack.len()),
            _ => {}
        }
        if let Some(pd) = *prop_depth {
            if stack.len() == pd + 1 {
                props.push((name.clone(), PropVal::default()));
            } else if stack.len() > pd + 1 {
                if let Some((_, p)) = props.last_mut() {
                    p.children.push(name.clone());
                    if let Some(c) = comp_name {
                        p.comps.push(c);
                    }
                }
            }
        }
        stack.push(name);
    };
    loop {
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        let end = match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let name = AsRef::<str>::as_ref(&e.local_name()).to_string();
                let comp = (name == "comp")
                    .then(|| e.attributes().flatten().find(|a| AsRef::<str>::as_ref(&a.key.local_name()) == "name").and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.trim().to_ascii_uppercase())))
                    .flatten();
                text.clear();
                open(name, comp, &mut stack, &mut props, &mut prop_depth, &mut cur, &mut status);
                matches!(ev, Event::Empty(_))
            }
            Event::End(_) => true,
            Event::Text(t) => {
                text.push_str(&t.xml10_content());
                false
            }
            Event::CData(c) => {
                text.push_str(&c.xml10_content());
                false
            }
            Event::GeneralRef(r) => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    text.push(c);
                } else if let Some(c) = entity(AsRef::<str>::as_ref(r)) {
                    text.push(c);
                }
                false
            }
            _ => false,
        };
        if !end {
            continue;
        }
        let Some(name) = stack.pop() else { continue };
        let parent = stack.last().map(|s| s.as_str()).unwrap_or("");
        match prop_depth {
            Some(pd) if stack.len() == pd + 1 => {
                if let Some((_, p)) = props.last_mut() {
                    p.text = std::mem::take(&mut text);
                }
            }
            Some(pd) if stack.len() > pd + 1 && name == "href" => {
                if let Some((_, p)) = props.last_mut() {
                    p.hrefs.push(text.trim().to_string());
                }
            }
            _ => {}
        }
        match name.as_str() {
            "href" if parent == "response" => {
                if let Some(r) = cur.as_mut() {
                    r.href = text.trim().to_string();
                }
            }
            "status" if parent == "propstat" => status = text.trim().to_string(),
            "prop" if prop_depth == Some(stack.len()) => prop_depth = None,
            "propstat" => {
                if let Some(r) = cur.as_mut() {
                    if status.is_empty() || status.contains(" 200") {
                        r.props.extend(props.drain(..));
                    }
                }
                props.clear();
            }
            "response" => out.extend(cur.take()),
            _ => {}
        }
    }
    out
}

/// A server may point to another host of its own (iCloud: caldav.icloud.com → p52-caldav.icloud.com), never elsewhere:
/// the same host, or one under the same parent domain, and no step down from https.
/// shortcut: "parent domain" is the host minus its first label, which is too wide for a bare "example.co.uk"; a public suffix list would be exact.
fn same_site(base: &Url, next: &Url) -> bool {
    let (Some(a), Some(b)) = (base.host_str(), next.host_str()) else { return false };
    if base.scheme() == "https" && next.scheme() != "https" {
        return false;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    match a.split_once('.') {
        Some((_, parent)) if parent.contains('.') => b.to_ascii_lowercase().ends_with(&format!(".{}", parent.to_ascii_lowercase())),
        _ => false,
    }
}

fn join(base: &Url, href: &str) -> Result<Url, String> {
    let url = base.join(href.trim()).map_err(|_| "parse".to_string())?;
    if same_site(base, &url) {
        Ok(url)
    } else {
        Err("failed".into())
    }
}

/// The client must not follow redirects itself: it would turn PROPFIND into GET. Redirects are followed here, with the
/// same method and body, only within the server (`same_site`). Answers the final URL, which relative hrefs are read against.
async fn request(client: &reqwest::Client, method: &str, url: &Url, depth: &str, body: &str, auth: &Auth<'_>) -> Result<(Url, Vec<Response>), String> {
    let method = Method::from_bytes(method.as_bytes()).map_err(|_| "failed".to_string())?;
    let mut at = url.clone();
    let mut hops = 0;
    let r = loop {
        let r = client
            .request(method.clone(), at.clone())
            .basic_auth(auth.user, Some(auth.pass))
            .header("Depth", depth)
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body.to_string())
            .send()
            .await
            .map_err(super::net_error)?;
        if !r.status().is_redirection() {
            break r;
        }
        hops += 1;
        let next = r.headers().get("location").and_then(|l| l.to_str().ok()).ok_or("failed")?;
        if hops > 5 {
            return Err("failed".into());
        }
        at = join(&at, next)?;
    };
    super::check_status(r.status())?;
    let text = super::read_capped(r, MAX_BYTES).await?;
    Ok((at, multistatus(&text)))
}

/// The calendars (with events) the URL leads to: a calendar itself, a calendar home, a principal or the server
/// (then through `current-user-principal`, and `/.well-known/caldav` when the server root says nothing).
pub async fn discover(client: &reqwest::Client, url: &Url, auth: &Auth<'_>) -> Result<Vec<Calendar>, String> {
    let mut first = request(client, "PROPFIND", url, "0", PRINCIPAL, auth).await;
    let says_nothing = |r: &Result<(Url, Vec<Response>), String>| match r {
        Ok((_, list)) => list.iter().all(|x| !x.is_calendar() && x.href_of("calendar-home-set").is_none() && x.href_of("current-user-principal").is_none()),
        Err(e) => e == "not-found" || e == "failed",
    };
    if says_nothing(&first) && matches!(url.path(), "" | "/") {
        let known = url.join("/.well-known/caldav").map_err(|_| "bad-url".to_string())?;
        first = request(client, "PROPFIND", &known, "0", PRINCIPAL, auth).await;
    }
    let (at, first) = first?;
    if let Some(cal) = first.iter().find(|r| r.is_calendar()) {
        let href = if cal.href.is_empty() { at.clone() } else { join(&at, &cal.href)? };
        let name = cal.props.get("displayname").map(|p| p.text.trim().to_string()).unwrap_or_default();
        return Ok(vec![Calendar { href, name, color: String::new(), writable: cal.is_writable() }]);
    }
    let mut home = first.iter().find_map(|r| r.href_of("calendar-home-set")).map(|h| join(&at, h)).transpose()?;
    if home.is_none() {
        if let Some(principal) = first.iter().find_map(|r| r.href_of("current-user-principal")) {
            let (principal, r) = request(client, "PROPFIND", &join(&at, principal)?, "0", PRINCIPAL, auth).await?;
            home = r.iter().find_map(|x| x.href_of("calendar-home-set")).map(|h| join(&principal, h)).transpose()?;
        }
    }
    // Nothing points further: take the URL as the calendar home.
    let (home, list) = request(client, "PROPFIND", &home.unwrap_or(at), "1", CALENDARS, auth).await?;
    let calendars: Vec<Calendar> = list
        .iter()
        .filter(|r| r.is_calendar())
        .filter(|r| r.props.get("supported-calendar-component-set").is_none_or(|p| p.comps.is_empty() || p.comps.iter().any(|c| c == "VEVENT")))
        .filter_map(|r| {
            let href = join(&home, &r.href).ok()?;
            let fallback = href.path_segments().and_then(|s| s.filter(|x| !x.is_empty()).last()).unwrap_or("").to_string();
            let name = r.props.get("displayname").map(|p| p.text.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or(fallback);
            let color = r.props.get("calendar-color").and_then(|p| super::ics::parse_color(&p.text)).unwrap_or_default();
            Some(Calendar { href, name, color, writable: r.is_writable() })
        })
        .collect();
    if calendars.is_empty() {
        return Err("no-calendars".into());
    }
    Ok(calendars)
}

/// The iCalendar texts (with resource URL and etag) of the events in [from, to) (UTC, `20261101T000000Z`).
pub async fn events(client: &reqwest::Client, calendar: &Url, auth: &Auth<'_>, from: &str, to: &str) -> Result<Vec<(Option<Url>, String, String)>, String> {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{from}" end="{to}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#
    );
    let (at, list) = request(client, "REPORT", calendar, "1", &body, auth).await?;
    Ok(list
        .into_iter()
        .filter_map(|mut r| {
            let text = r.props.remove("calendar-data")?.text;
            if text.trim().is_empty() {
                return None;
            }
            let etag = r.props.remove("getetag").map(|p| p.text.trim().to_string()).unwrap_or_default();
            let href = if r.href.is_empty() { None } else { join(&at, &r.href).ok() };
            Some((href, etag, text))
        })
        .collect())
}

/// Escapes RFC 5545 TEXT values (`\`, `;`, `,`, newlines).
pub fn escape_ics_text(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            ';' => out.push_str(r"\;"),
            ',' => out.push_str(r"\,"),
            '\r' => {}
            '\n' => out.push_str(r"\n"),
            _ => out.push(c),
        }
    }
    out
}

fn format_dt_lines(start_ms: i64, end_ms: i64, all_day: bool, now_ms: i64, local: &TimeZone) -> Result<(String, String, String), String> {
    let stamp = Timestamp::from_millisecond(now_ms).map_err(|_| "failed".to_string())?.strftime("%Y%m%dT%H%M%SZ").to_string();
    let start_ts = Timestamp::from_millisecond(start_ms).map_err(|_| "failed".to_string())?;
    let end_ts = Timestamp::from_millisecond(end_ms).map_err(|_| "failed".to_string())?;
    let (dtstart, dtend) = if all_day {
        let s_date = local.to_datetime(start_ts).date();
        let mut e_date = local.to_datetime(end_ts).date();
        if e_date <= s_date {
            e_date = super::recur::add_days(s_date, 1).ok_or("failed")?;
        }
        (
            format!("DTSTART;VALUE=DATE:{}", s_date.strftime("%Y%m%d")),
            format!("DTEND;VALUE=DATE:{}", e_date.strftime("%Y%m%d")),
        )
    } else {
        (
            format!("DTSTART:{}", start_ts.strftime("%Y%m%dT%H%M%SZ")),
            format!("DTEND:{}", end_ts.strftime("%Y%m%dT%H%M%SZ")),
        )
    };
    Ok((stamp, dtstart, dtend))
}

/// Builds a minimal RFC 5545 VCALENDAR with one VEVENT, using UTC timestamps for timed events, VALUE=DATE for all-day ones,
/// and RFC 7986 CSS colour names for COLOR.
pub fn build_vevent_ics(uid: &str, title: &str, location: &str, description: &str, color: &str, start_ms: i64, end_ms: i64, all_day: bool, now_ms: i64, local: &TimeZone) -> Result<String, String> {
    let (stamp, dtstart, dtend) = format_dt_lines(start_ms, end_ms, all_day, now_ms, local)?;
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//Crest//Calendar//EN".to_string(),
        "BEGIN:VEVENT".to_string(),
        format!("UID:{uid}"),
        format!("DTSTAMP:{stamp}"),
        dtstart,
        dtend,
        format!("SUMMARY:{}", escape_ics_text(title)),
    ];
    if !location.is_empty() {
        lines.push(format!("LOCATION:{}", escape_ics_text(location)));
    }
    if !description.is_empty() {
        lines.push(format!("DESCRIPTION:{}", escape_ics_text(description)));
    }
    if let Some(css) = super::ics::css_color_name(color) {
        lines.push(format!("COLOR:{css}"));
    }
    lines.push("END:VEVENT".to_string());
    lines.push("END:VCALENDAR".to_string());
    Ok(format!("{}\r\n", lines.join("\r\n")))
}

/// True when an ICS resource appears safe to edit in place (a single non-recurring VEVENT).
pub fn is_single_editable_ics(raw_ics: &str) -> bool {
    let mut vevents = 0usize;
    let mut in_event = false;
    let mut depth = 0usize;
    for raw in unfold_lines(raw_ics) {
        let up = raw.trim().to_ascii_uppercase();
        if up == "BEGIN:VEVENT" {
            vevents += 1;
            in_event = true;
            depth = 0;
        } else if up == "END:VEVENT" {
            in_event = false;
        } else if in_event {
            if up.starts_with("BEGIN:") {
                depth += 1;
            } else if up.starts_with("END:") {
                depth = depth.saturating_sub(1);
            } else if depth == 0 && (up.starts_with("RRULE:") || up.starts_with("RRULE;") || up.starts_with("RDATE:") || up.starts_with("RDATE;")) {
                return false;
            }
        }
    }
    vevents == 1
}

fn unfold_lines(raw_ics: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw_ics.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            if let Some(last) = out.last_mut() {
                last.push_str(&line[1..]);
            }
        } else {
            out.push(line.to_string());
        }
    }
    out
}

/// Updates only the fields present in `patch` inside a single non-recurring VEVENT, leaving every untouched property
/// (including times, long descriptions, UID, VALARM, ATTENDEE, etc.) exactly as read from the server.
pub fn patch_vevent_ics(raw_ics: &str, patch: &Patch<'_>, now_ms: i64, local: &TimeZone) -> Result<String, String> {
    if !is_single_editable_ics(raw_ics) {
        return Err("read-only".into());
    }
    let stamp = Timestamp::from_millisecond(now_ms).map_err(|_| "failed".to_string())?.strftime("%Y%m%dT%H%M%SZ").to_string();
    let when_lines = match patch.when {
        Some((start_ms, end_ms, all_day)) => {
            let (_, dtstart, dtend) = format_dt_lines(start_ms, end_ms, all_day, now_ms, local)?;
            Some((dtstart, dtend))
        }
        None => None,
    };
    let mut out: Vec<String> = Vec::new();
    let mut in_event = false;
    let mut depth = 0usize;
    for line in unfold_lines(raw_ics) {
        let up = line.trim().to_ascii_uppercase();
        if up == "BEGIN:VEVENT" {
            in_event = true;
            depth = 0;
            out.push(line);
            continue;
        }
        if in_event && up == "END:VEVENT" && depth == 0 {
            out.push(format!("DTSTAMP:{stamp}"));
            if let Some((dtstart, dtend)) = &when_lines {
                out.push(dtstart.clone());
                out.push(dtend.clone());
            }
            if let Some(title) = patch.title {
                out.push(format!("SUMMARY:{}", escape_ics_text(title)));
            }
            if let Some(location) = patch.location {
                if !location.is_empty() {
                    out.push(format!("LOCATION:{}", escape_ics_text(location)));
                }
            }
            if let Some(description) = patch.description {
                if !description.is_empty() {
                    out.push(format!("DESCRIPTION:{}", escape_ics_text(description)));
                }
            }
            if let Some(color) = patch.color {
                if let Some(css) = super::ics::css_color_name(color) {
                    out.push(format!("COLOR:{css}"));
                }
            }
            in_event = false;
            out.push(line);
            continue;
        }
        if in_event {
            if up.starts_with("BEGIN:") {
                depth += 1;
                out.push(line);
                continue;
            }
            if up.starts_with("END:") {
                depth = depth.saturating_sub(1);
                out.push(line);
                continue;
            }
            if depth == 0 {
                let prop_name = line.split([':', ';']).next().unwrap_or("").trim().to_ascii_uppercase();
                let replace = prop_name == "DTSTAMP"
                    || (patch.title.is_some() && prop_name == "SUMMARY")
                    || (patch.location.is_some() && prop_name == "LOCATION")
                    || (patch.description.is_some() && prop_name == "DESCRIPTION")
                    || (patch.color.is_some() && prop_name == "COLOR")
                    || (when_lines.is_some() && matches!(prop_name.as_str(), "DTSTART" | "DTEND" | "DURATION"));
                if replace {
                    continue;
                }
            }
        }
        out.push(line);
    }
    Ok(format!("{}\r\n", out.join("\r\n")))
}

fn event_url(calendar: &Url, uid: &str) -> Result<Url, String> {
    let mut base = calendar.clone();
    if !base.path().ends_with('/') {
        let p = format!("{}/", base.path());
        base.set_path(&p);
    }
    join(&base, &format!("{uid}.ics"))
}

fn response_etag(r: &reqwest::Response) -> String {
    r.headers().get("etag").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).unwrap_or_default()
}

async fn put_raw(client: &reqwest::Client, url: &Url, auth: &Auth<'_>, ics_body: &str, create_only: bool, if_match: Option<&str>) -> Result<(Url, String), String> {
    let mut at = url.clone();
    let mut hops = 0;
    let r = loop {
        let mut req = client
            .put(at.clone())
            .basic_auth(auth.user, Some(auth.pass))
            .header("Content-Type", "text/calendar; charset=utf-8");
        if create_only {
            req = req.header("If-None-Match", "*");
        } else if let Some(etag) = if_match.filter(|s| !s.is_empty()) {
            req = req.header("If-Match", etag);
        }
        let r = req.body(ics_body.to_string()).send().await.map_err(super::net_error)?;
        if !r.status().is_redirection() {
            break r;
        }
        hops += 1;
        let next = r.headers().get("location").and_then(|l| l.to_str().ok()).ok_or("failed")?;
        if hops > 5 {
            return Err("failed".into());
        }
        at = join(&at, next)?;
    };
    let etag = response_etag(&r);
    match r.status().as_u16() {
        200..=299 => Ok((at, etag)),
        401 => Err("auth".into()),
        403 | 405 => Err("read-only".into()),
        404 | 410 => Err("not-found".into()),
        412 => Err("conflict".into()),
        _ => Err("failed".into()),
    }
}

/// Creates a new VEVENT on the CalDAV collection via RFC 4791 PUT (`If-None-Match: *`), returning its URL and etag.
pub async fn put_event(client: &reqwest::Client, calendar: &Url, auth: &Auth<'_>, uid: &str, ics_body: &str) -> Result<(Url, String), String> {
    let target = event_url(calendar, uid)?;
    put_raw(client, &target, auth, ics_body, true, None).await
}

/// Fetches an existing CalDAV event resource, verifies its etag if known, patches only changed fields and writes it back with `If-Match`.
pub async fn update_event(
    client: &reqwest::Client,
    event_href: &Url,
    auth: &Auth<'_>,
    expected_etag: &str,
    patch: &Patch<'_>,
    now_ms: i64,
    local: &TimeZone,
) -> Result<(String, String), String> {
    let mut at = event_href.clone();
    let mut hops = 0;
    let r = loop {
        let r = client
            .get(at.clone())
            .basic_auth(auth.user, Some(auth.pass))
            .header("Accept", "text/calendar, */*")
            .send()
            .await
            .map_err(super::net_error)?;
        if !r.status().is_redirection() {
            break r;
        }
        hops += 1;
        let next = r.headers().get("location").and_then(|l| l.to_str().ok()).ok_or("failed")?;
        if hops > 5 {
            return Err("failed".into());
        }
        at = join(&at, next)?;
    };
    super::check_status(r.status())?;
    let current_etag = response_etag(&r);
    if !expected_etag.is_empty() && !current_etag.is_empty() && expected_etag != current_etag {
        return Err("conflict".into());
    }
    let raw = super::read_capped(r, MAX_BYTES).await?;
    let patched = patch_vevent_ics(&raw, patch, now_ms, local)?;
    let match_etag = if !expected_etag.is_empty() { expected_etag } else { current_etag.as_str() };
    let (_, next_etag) = put_raw(client, &at, auth, &patched, false, Some(match_etag)).await?;
    Ok((patched, next_etag))
}

/// Deletes an existing single non-recurring CalDAV event resource via HTTP DELETE with `If-Match` when an etag is known.
pub async fn delete_event(client: &reqwest::Client, event_href: &Url, auth: &Auth<'_>, expected_etag: &str) -> Result<(), String> {
    let mut at = event_href.clone();
    let mut hops = 0;
    let r = loop {
        let r = client
            .get(at.clone())
            .basic_auth(auth.user, Some(auth.pass))
            .header("Accept", "text/calendar, */*")
            .send()
            .await
            .map_err(super::net_error)?;
        if !r.status().is_redirection() {
            break r;
        }
        hops += 1;
        let next = r.headers().get("location").and_then(|l| l.to_str().ok()).ok_or("failed")?;
        if hops > 5 {
            return Err("failed".into());
        }
        at = join(&at, next)?;
    };
    if matches!(r.status().as_u16(), 404 | 410) {
        return Ok(());
    }
    super::check_status(r.status())?;
    let current_etag = response_etag(&r);
    if !expected_etag.is_empty() && !current_etag.is_empty() && expected_etag != current_etag {
        return Err("conflict".into());
    }
    let raw = super::read_capped(r, MAX_BYTES).await?;
    if !is_single_editable_ics(&raw) {
        return Err("read-only".into());
    }
    let match_etag = if !expected_etag.is_empty() { expected_etag } else { current_etag.as_str() };
    let mut del_at = at;
    let mut del_hops = 0;
    let del = loop {
        let mut req = client.delete(del_at.clone()).basic_auth(auth.user, Some(auth.pass));
        if !match_etag.is_empty() {
            req = req.header("If-Match", match_etag);
        }
        let r = req.send().await.map_err(super::net_error)?;
        if !r.status().is_redirection() {
            break r;
        }
        del_hops += 1;
        let next = r.headers().get("location").and_then(|l| l.to_str().ok()).ok_or("failed")?;
        if del_hops > 5 {
            return Err("failed".into());
        }
        del_at = join(&del_at, next)?;
    };
    match del.status().as_u16() {
        200..=299 | 404 | 410 => Ok(()),
        401 => Err("auth".into()),
        403 | 405 => Err("read-only".into()),
        412 => Err("conflict".into()),
        _ => Err("failed".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn reads_a_calendar_home_listing_and_write_privileges() {
        let xml = r#"<?xml version="1.0"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:A="http://apple.com/ns/ical/">
  <D:response><D:href>/cal/user/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype><D:displayname>Home</D:displayname></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response><D:href>/cal/user/work/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Work &amp; more</D:displayname><A:calendar-color>#FF9500FF</A:calendar-color>
      <D:current-user-privilege-set><D:privilege><D:read/></D:privilege><D:privilege><D:write-content/></D:privilege></D:current-user-privilege-set>
      <C:supported-calendar-component-set><C:comp name="VEVENT"/></C:supported-calendar-component-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
    <D:propstat><D:prop><D:getctag/></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>
  </D:response>
  <D:response><D:href>/cal/user/shared-ro/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Shared RO</D:displayname>
      <D:current-user-privilege-set><D:privilege><D:read/></D:privilege></D:current-user-privilege-set>
      <C:supported-calendar-component-set><C:comp name="VEVENT"/></C:supported-calendar-component-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response><D:href>/cal/user/tasks/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype><C:supported-calendar-component-set><C:comp name="VTODO"/></C:supported-calendar-component-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
        let r = multistatus(xml);
        assert_eq!(r.len(), 4);
        assert!(!r[0].is_calendar());
        assert!(r[1].is_calendar());
        assert!(r[1].is_writable());
        assert_eq!(r[1].href, "/cal/user/work/");
        assert_eq!(r[1].props["displayname"].text, "Work & more");
        assert_eq!(r[1].props["calendar-color"].text, "#FF9500FF");
        assert_eq!(r[1].props["supported-calendar-component-set"].comps, ["VEVENT"]);
        assert!(!r[1].props.contains_key("getctag"));
        assert!(r[2].is_calendar());
        assert!(!r[2].is_writable());
        assert_eq!(r[3].props["supported-calendar-component-set"].comps, ["VTODO"]);
    }

    #[test]
    fn reads_principal_and_home_hrefs_and_calendar_data_with_etag() {
        let xml = r#"<multistatus xmlns="DAV:"><response><href>/</href><propstat><prop><current-user-principal><href>/principals/me/</href></current-user-principal><calendar-home-set xmlns="urn:ietf:params:xml:ns:caldav"><href xmlns="DAV:">https://p52-caldav.icloud.com/123/calendars/</href></calendar-home-set></prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#;
        let r = multistatus(xml);
        assert_eq!(r[0].href_of("current-user-principal"), Some("/principals/me/"));
        assert_eq!(r[0].href_of("calendar-home-set"), Some("https://p52-caldav.icloud.com/123/calendars/"));
        let xml = "<d:multistatus xmlns:d=\"DAV:\" xmlns:cal=\"urn:ietf:params:xml:ns:caldav\"><d:response><d:href>/c/1.ics</d:href><d:propstat><d:prop><d:getetag>\"etag-1\"</d:getetag><cal:calendar-data><![CDATA[BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n]]></cal:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response><d:response><d:href>/c/2.ics</d:href><d:propstat><d:prop><cal:calendar-data>BEGIN:VCALENDAR&#13;\nSUMMARY:a &lt; b&#13;\nEND:VCALENDAR</cal:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>";
        let r = multistatus(xml);
        assert_eq!(r[0].props["getetag"].text, "\"etag-1\"");
        assert_eq!(r[0].props["calendar-data"].text, "BEGIN:VCALENDAR\nEND:VCALENDAR\n");
        assert_eq!(r[1].props["calendar-data"].text, "BEGIN:VCALENDAR\r\nSUMMARY:a < b\r\nEND:VCALENDAR");
    }

    #[test]
    fn builds_rfc7986_css_color_and_diff_only_patches() {
        let tz = TimeZone::UTC;
        let start = Timestamp::from_str("2026-12-22T15:00:00Z").unwrap().as_millisecond();
        let end = Timestamp::from_str("2026-12-22T16:00:00Z").unwrap().as_millisecond();
        let built = build_vevent_ics("crest-1", "Sync, Team; Q4", "Room A", "Agenda\nLine 2", "#30d158", start, end, false, start, &tz).unwrap();
        assert!(built.contains("COLOR:mediumseagreen\r\n"));
        assert!(!built.contains("COLOR:#"));
        assert!(built.contains("SUMMARY:Sync\\, Team\\; Q4\r\n"));

        // Diff-only patch changing only SUMMARY must leave DTSTART, DTEND, LOCATION, DESCRIPTION and COLOR untouched.
        let patched = patch_vevent_ics(&built, &Patch { title: Some("Sync Q4"), ..Default::default() }, end, &tz).unwrap();
        assert!(patched.contains("SUMMARY:Sync Q4\r\n"));
        assert!(patched.contains("DTSTART:20261222T150000Z\r\n"));
        assert!(patched.contains("DTEND:20261222T160000Z\r\n"));
        assert!(patched.contains("LOCATION:Room A\r\n"));
        assert!(patched.contains("DESCRIPTION:Agenda\\nLine 2\r\n"));
        assert!(patched.contains("COLOR:mediumseagreen\r\n"));

        // Round-trip via ics parser recovers the hex colour from the CSS3 name.
        let from = Timestamp::from_str("2026-12-20T00:00:00Z").unwrap();
        let to = Timestamp::from_str("2026-12-25T00:00:00Z").unwrap();
        let (_, events) = super::super::ics::events(&[patched.as_str()], "c1", from, to, &tz).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].color, "#30d158");
    }
}
