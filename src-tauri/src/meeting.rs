//! A local, opt-in meeting indicator (Meet, Teams, Zoom).
//!
//! Detection reads only Windows' local microphone consent store, active WASAPI capture sessions
//! and visible top-level window titles: no browser tab inspection, no audio/video capture, no network requests.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, AudioSessionStateActive, IAudioSessionControl2,
    IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow, ShowWindow,
    GWL_EXSTYLE, SW_RESTORE, WS_EX_TOOLWINDOW,
};

use crate::privacy;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingInfo {
    provider: &'static str,
    app_name: &'static str,
    title: String,
    hwnd: isize,
    pid: u32,
    mic_muted: Option<bool>,
}

#[derive(Clone)]
struct ConfirmedCall {
    hwnd: isize,
    pid: u32,
    exe: String,
    provider: &'static str,
    app_name: &'static str,
    title: String,
    seen_at: Instant,
}

const CONFIRMED_CALL_TTL: Duration = Duration::from_secs(10);
static LAST_CALL: Mutex<Option<ConfirmedCall>> = Mutex::new(None);

#[tauri::command(async)]
pub fn meeting_state() -> Option<MeetingInfo> {
    let active = active_mic_apps();
    if active.is_empty() {
        *LAST_CALL.lock().unwrap() = None;
        return None;
    }
    let mut best = None;
    let mut search = Search { active: &active, best: &mut best };
    unsafe {
        let _ = EnumWindows(Some(enum_window), LPARAM(&mut search as *mut _ as isize));
    }
    let now = Instant::now();
    let mut info = if let Some((_, exe, info)) = best {
        *LAST_CALL.lock().unwrap() = Some(ConfirmedCall {
            hwnd: info.hwnd,
            pid: info.pid,
            exe,
            provider: info.provider,
            app_name: info.app_name,
            title: info.title.clone(),
            seen_at: now,
        });
        info
    } else if let Some(info) = confirmed_still_live(&active, now) {
        info
    } else {
        *LAST_CALL.lock().unwrap() = None;
        return None;
    };
    info.mic_muted = crate::mic::muted();
    Some(info)
}

#[tauri::command]
pub fn meeting_focus(hwnd: isize) -> Result<(), String> {
    if !verify_meeting_hwnd_cached(hwnd) {
        return Err("meeting-ended".into());
    }
    if bring_to_front(HWND(hwnd as *mut _)) {
        Ok(())
    } else {
        Err("focus-refused".into())
    }
}

/// Combines Windows' ConsentStore microphone records with active WASAPI capture sessions (`eConsole` and
/// `eCommunications`), so Chromium browsers whose sandboxed AudioService does not update ConsentStore still match.
fn active_mic_apps() -> Vec<String> {
    let mut apps = privacy::active_microphone_apps();
    for exe in active_capture_exes() {
        if !apps.iter().any(|a| a == &exe) {
            apps.push(exe);
        }
    }
    apps
}

fn active_capture_exes() -> Vec<String> {
    let own_pid = std::process::id();
    let mut out = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(devices) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return out;
        };
        for role in [eCommunications, eConsole] {
            let Ok(device) = devices.GetDefaultAudioEndpoint(eCapture, role) else { continue };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
            let Ok(count) = sessions.GetCount() else { continue };
            for i in 0..count {
                let Ok(ctl) = sessions.GetSession(i) else { continue };
                if ctl.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
                let Ok(pid) = ctl2.GetProcessId() else { continue };
                if pid == 0 || pid == own_pid {
                    continue;
                }
                if let Some(exe) = executable(pid) {
                    if !out.iter().any(|e| e == &exe) {
                        out.push(exe);
                    }
                }
            }
        }
    }
    out
}

fn confirmed_still_live(active: &[String], now: Instant) -> Option<MeetingInfo> {
    let mut guard = LAST_CALL.lock().unwrap();
    let last = guard.as_mut()?;
    if !app_has_mic(active, &last.exe, last.provider) {
        return None;
    }
    let current = HWND(last.hwnd as *mut _);
    if !unsafe { IsWindow(Some(current)).as_bool() && IsWindowVisible(current).as_bool() } {
        let fallback = find_visible_exe_window(&last.exe)?;
        last.hwnd = fallback.0 as isize;
    }
    last.seen_at = now;
    Some(MeetingInfo {
        provider: last.provider,
        app_name: last.app_name,
        title: last.title.clone(),
        hwnd: last.hwnd,
        pid: last.pid,
        mic_muted: None,
    })
}

struct ExeWindowSearch<'a> {
    exe: &'a str,
    found: Option<HWND>,
}

unsafe extern "system" fn enum_exe_window(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    let search = unsafe { &mut *(data.0 as *mut ExeWindowSearch<'_>) };
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return true.into();
    }
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 || window_title(hwnd).trim().is_empty() {
        return true.into();
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if executable(pid).as_deref() == Some(search.exe) {
        search.found = Some(hwnd);
        return false.into();
    }
    true.into()
}

fn find_visible_exe_window(exe: &str) -> Option<HWND> {
    let mut search = ExeWindowSearch { exe, found: None };
    unsafe {
        let _ = EnumWindows(Some(enum_exe_window), LPARAM(&mut search as *mut _ as isize));
    }
    search.found
}

struct Search<'a> {
    active: &'a [String],
    best: &'a mut Option<(u8, String, MeetingInfo)>,
}

unsafe extern "system" fn enum_window(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    let search = unsafe { &mut *(data.0 as *mut Search<'_>) };
    if let Some((score, exe, info)) = inspect_window(hwnd, search.active) {
        let replace = match search.best {
            None => true,
            Some((best_score, _, _)) => score > *best_score,
        };
        if replace {
            *search.best = Some((score, exe, info));
            if score >= 2 {
                return false.into();
            }
        }
    }
    true.into()
}

/// Verifies a meeting HWND on the UI thread without touching WASAPI/COM (which must stay on MTA worker
/// threads so WebView2's STA thread never deadlocks on AudioSrv RPC).
fn verify_meeting_hwnd_cached(raw: isize) -> bool {
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut _);
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    if LAST_CALL
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|c| c.hwnd == raw && c.seen_at.elapsed() <= CONFIRMED_CALL_TTL)
    {
        return true;
    }
    let active = privacy::active_microphone_apps();
    !active.is_empty() && inspect_window(hwnd, &active).is_some()
}

fn inspect_window(hwnd: HWND, active: &[String]) -> Option<(u8, String, MeetingInfo)> {
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return None;
    }
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return None;
    }
    let title = window_title(hwnd);
    if title.trim().is_empty() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    let exe = executable(pid)?;
    let (provider, app_name, score) = classify(&exe, &title)?;
    if !app_has_mic(active, &exe, provider) {
        return None;
    }
    Some((
        score,
        exe,
        MeetingInfo {
            provider,
            app_name,
            title,
            hwnd: hwnd.0 as isize,
            pid,
            mic_muted: None,
        },
    ))
}

fn window_title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn executable(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let mut buf = [0u16; 512];
    let mut length = buf.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut length).ok()
    };
    let _ = unsafe { CloseHandle(process) };
    result?;
    Some(
        String::from_utf16_lossy(&buf[..length as usize])
            .rsplit(['\\', '/'])
            .next()?
            .to_lowercase(),
    )
}

fn is_browser(exe: &str) -> bool {
    matches!(
        exe,
        "chrome.exe" | "msedge.exe" | "brave.exe" | "firefox.exe" | "vivaldi.exe" | "opera.exe" | "aside.exe" | "arc.exe"
    )
}

fn app_has_mic(active: &[String], exe: &str, provider: &str) -> bool {
    active.iter().any(|name| {
        name == exe
            || (provider == "teams" && (name.contains("msteams") || name == "ms-teams.exe" || name == "teams.exe"))
            || (provider == "zoom" && (name == "zoom.exe" || name == "cpthost.exe"))
    })
}

/// Classifies a visible top-level window into `(provider, display_name, priority_score)`.
/// Score 2 = explicit call/meeting window title; score 1 = native call app with any non-empty title.
fn classify(exe: &str, title: &str) -> Option<(&'static str, &'static str, u8)> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }
    let norm = normalize_title(trimmed);
    match exe {
        "zoom.exe" | "cpthost.exe" => {
            let score = if norm.contains("zoom meeting") || norm.contains("zoom workplace") { 2 } else { 1 };
            return Some(("zoom", "Zoom", score));
        }
        "ms-teams.exe" | "teams.exe" => {
            let score = if norm.contains("meeting") || norm.contains("call") || norm.contains("reuniao") || norm.contains("reunião") {
                2
            } else {
                1
            };
            return Some(("teams", "Teams", score));
        }
        _ => {}
    }
    if !is_browser(exe) {
        return None;
    }
    if is_google_meet_title(&norm) {
        Some(("meet", "Meet", 2))
    } else if norm.contains("microsoft teams") || norm.contains("teams meeting") {
        Some(("teams", "Teams", 2))
    } else if norm.contains("zoom meeting") || norm.contains("zoom workplace") {
        Some(("zoom", "Zoom", 2))
    } else {
        None
    }
}

fn is_google_meet_title(norm: &str) -> bool {
    norm.contains("google meet")
        || norm.starts_with("meet - ")
        || norm.starts_with("meet: ")
        || norm.contains(" - meet")
        || norm.contains(" | meet:")
        || norm.contains(" | meet -")
}

/// Lowercases and normalizes Unicode dash separators (en/em dash) to ASCII hyphen so browser
/// titles like Google Meet's room separator match reliably.
fn normalize_title(title: &str) -> String {
    title
        .to_lowercase()
        .replace(['\u{2013}', '\u{2014}'], "-")
}

fn bring_to_front(hwnd: HWND) -> bool {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
            return true;
        }
        let alt = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_MENU, dwFlags: flags, ..Default::default() } },
        };
        SendInput(&[alt(Default::default()), alt(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
        SetForegroundWindow(hwnd).as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::{app_has_mic, classify, is_browser, meeting_focus};

    #[test]
    fn only_known_call_processes_and_browser_meeting_titles_match() {
        assert_eq!(classify("ms-teams.exe", "Daily standup | Microsoft Teams"), Some(("teams", "Teams", 1)));
        assert_eq!(classify("ms-teams.exe", "Product meeting"), Some(("teams", "Teams", 2)));
        assert_eq!(classify("zoom.exe", "Zoom Meeting"), Some(("zoom", "Zoom", 2)));
        assert_eq!(classify("zoom.exe", "Zoom"), Some(("zoom", "Zoom", 1)));
        // Empty titles are ignored so invisible helper windows are never picked.
        assert_eq!(classify("zoom.exe", ""), None);
        assert_eq!(classify("ms-teams.exe", "   "), None);
        // Google Meet titles use an en dash in English and a colon in Portuguese/Spanish/French/Italian.
        assert_eq!(classify("chrome.exe", "Meet \u{2013} abc-defg-hij - Google Chrome"), Some(("meet", "Meet", 2)));
        assert_eq!(classify("aside.exe", "Meet: why-nkvd-tqs - Aside"), Some(("meet", "Meet", 2)));
        assert_eq!(classify("chrome.exe", "Meet: why-nkvd-tqs - Google Chrome"), Some(("meet", "Meet", 2)));
        assert_eq!(classify("msedge.exe", "Meet - abc-defg-hij - Microsoft Edge"), Some(("meet", "Meet", 2)));
        assert_eq!(classify("chrome.exe", "Reuniao - Google Meet"), Some(("meet", "Meet", 2)));
        assert_eq!(classify("brave.exe", "Sprint review | Microsoft Teams"), Some(("teams", "Teams", 2)));
        assert_eq!(classify("firefox.exe", "Zoom Meeting - Mozilla Firefox"), Some(("zoom", "Zoom", 2)));
        assert_eq!(classify("aside.exe", "Meeting notes - Aside"), None);
        assert_eq!(classify("chrome.exe", "Meetup - Google Chrome"), None);
        assert_eq!(classify("chrome.exe", "WhatsApp"), None);
        assert_eq!(classify("chrome.exe", "YouTube"), None);
        assert_eq!(classify("discord.exe", "Voice"), None);
    }

    #[test]
    fn is_browser_recognizes_supported_browsers_and_rejects_native_apps() {
        for exe in ["chrome.exe", "msedge.exe", "brave.exe", "firefox.exe", "vivaldi.exe", "opera.exe", "aside.exe", "arc.exe"] {
            assert!(is_browser(exe), "{exe} should be recognized");
        }
        for exe in ["zoom.exe", "ms-teams.exe", "discord.exe", "crest.exe"] {
            assert!(!is_browser(exe), "{exe} should not be recognized as a browser");
        }
    }

    #[test]
    fn mic_matching_handles_packaged_teams_and_zoom_helpers() {
        let active = vec!["msteams_8wekyb3d8bbwe".to_string(), "chrome.exe".to_string(), "aside.exe".to_string()];
        assert!(app_has_mic(&active, "ms-teams.exe", "teams"));
        assert!(app_has_mic(&active, "chrome.exe", "meet"));
        assert!(app_has_mic(&active, "aside.exe", "meet"));
        assert!(!app_has_mic(&active, "zoom.exe", "zoom"));
    }

    #[test]
    fn focus_rejects_an_empty_window_handle() {
        assert_eq!(meeting_focus(0), Err("meeting-ended".into()));
    }

    #[test]
    fn meeting_focus_never_calls_wasapi_on_main_thread() {
        let src = include_str!("meeting.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
        let body = &code[code.find("pub fn meeting_focus").unwrap()..code.find("fn active_mic_apps").unwrap()];
        assert!(!body.contains("active_mic_apps"), "UI-thread commands must not call WASAPI COM");
        assert!(!body.contains("active_capture_exes"), "UI-thread commands must not call WASAPI COM");
    }
}
