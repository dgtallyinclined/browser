// Browser: a thin shell on Windows WebView2.
// One window. The "chrome" webview draws the bar, tabs, side panel and status line;
// every tab is its own child webview placed over the content area.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, sync::Mutex};
use tauri::{
    webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder},
    window::WindowBuilder,
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WindowEvent,
};

const TOP: f64 = 86.0; // address bar + tab strip
const BOTTOM: f64 = 26.0; // status line
const PANEL: f64 = 300.0; // side panel width
const CLAUDE_PORT: u16 = 9222;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    tnr: bool,
    claude: bool,
    sleep_minutes: u32,
    theme: String, // "auto", "light" or "dark"
    merger: bool,  // sync bookmarks with the Bookmarks Merger app on this computer
    merger_dir: String, // folder that holds bookmarks_merger.py ("" = look in the usual places)
    pick_db: bool, // web pages' "attach file" opens Database (our Explorer app) to choose files
}
impl Default for Settings {
    fn default() -> Self {
        Settings { tnr: true, claude: false, sleep_minutes: 5, theme: "auto".into(), merger: false, merger_dir: String::new(), pick_db: true }
    }
}

struct Ui {
    panel_open: bool,
    active: Option<String>,
    settings: Settings,
    // The bars are drawn as glass right now (see refresh_glass).
    glass: bool,
    args: String,
    // A PDF or EPUB that Windows asked us to open when the app started.
    launch: Option<String>,
}

/// The first web address, or PDF, EPUB or web page file, on a command line
/// (how Windows hands us a link when Browser is the default browser, or a file from File Explorer).
fn doc_arg(argv: &[String]) -> Option<String> {
    argv.iter().skip(1).find(|a| {
        let l = a.to_lowercase();
        l.starts_with("http://") || l.starts_with("https://")
            || ([".pdf", ".epub", ".htm", ".html"].iter().any(|e| l.ends_with(e)) && std::path::Path::new(a.as_str()).is_file())
    }).cloned()
}

const REG_APP: &str = "Browser";
const REG_KEY: &str = r"Software\Clients\StartMenuInternet\KushilovBrowser";

/// Registers Browser with Windows as a web browser (for this user only), then opens
/// its page in Settings > Default apps, where Windows lets only the user make it the default.
#[tauri::command]
fn make_default() -> Result<(), String> {
    #[cfg(windows)]
    {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        let exe = std::env::current_exe().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        let open = format!("\"{exe}\" \"%1\"");
        let icon = format!("{exe},0");
        let cu = RegKey::predef(HKEY_CURRENT_USER);
        let e = |r: std::io::Result<()>| r.map_err(|e| e.to_string());
        for (prog, what) in [("KushilovBrowserURL", "Browser link"), ("KushilovBrowserHTML", "Browser web page")] {
            let (k, _) = cu.create_subkey(format!(r"Software\Classes\{prog}")).map_err(|e| e.to_string())?;
            e(k.set_value("", &what))?;
            if prog == "KushilovBrowserURL" { e(k.set_value("URL Protocol", &""))?; }
            e(cu.create_subkey(format!(r"Software\Classes\{prog}\DefaultIcon")).map_err(|e| e.to_string())?.0.set_value("", &icon))?;
            e(cu.create_subkey(format!(r"Software\Classes\{prog}\shell\open\command")).map_err(|e| e.to_string())?.0.set_value("", &open))?;
        }
        let (app, _) = cu.create_subkey(REG_KEY).map_err(|e| e.to_string())?;
        e(app.set_value("", &REG_APP))?;
        e(cu.create_subkey(format!(r"{REG_KEY}\DefaultIcon")).map_err(|e| e.to_string())?.0.set_value("", &icon))?;
        e(cu.create_subkey(format!(r"{REG_KEY}\shell\open\command")).map_err(|e| e.to_string())?.0.set_value("", &format!("\"{exe}\"")))?;
        let (cap, _) = cu.create_subkey(format!(r"{REG_KEY}\Capabilities")).map_err(|e| e.to_string())?;
        e(cap.set_value("ApplicationName", &REG_APP))?;
        e(cap.set_value("ApplicationDescription", &"A light, quiet browser"))?;
        e(cap.set_value("ApplicationIcon", &icon))?;
        let (urls, _) = cap.create_subkey("URLAssociations").map_err(|e| e.to_string())?;
        e(urls.set_value("http", &"KushilovBrowserURL"))?;
        e(urls.set_value("https", &"KushilovBrowserURL"))?;
        let (files, _) = cap.create_subkey("FileAssociations").map_err(|e| e.to_string())?;
        e(files.set_value(".htm", &"KushilovBrowserHTML"))?;
        e(files.set_value(".html", &"KushilovBrowserHTML"))?;
        let (reg, _) = cu.create_subkey(r"Software\RegisteredApplications").map_err(|e| e.to_string())?;
        e(reg.set_value(REG_APP, &format!(r"{REG_KEY}\Capabilities")))?;
        std::process::Command::new("explorer.exe")
            .arg("ms-settings:defaultapps?registeredAppUser=Browser")
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// True when Windows opens https links with Browser.
#[tauri::command]
fn is_default() -> bool {
    #[cfg(windows)]
    {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        let k = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice");
        if let Ok(k) = k {
            return k.get_value::<String, _>("ProgId").map(|p| p == "KushilovBrowserURL").unwrap_or(false);
        }
    }
    false
}

#[tauri::command]
fn launch_file(state: tauri::State<'_, Mutex<Ui>>) -> Option<String> {
    state.lock().unwrap().launch.take()
}

fn cfg_path(app: &AppHandle, name: &str) -> PathBuf {
    let dir = app.path().app_config_dir().unwrap_or_else(|_| PathBuf::from("."));
    let _ = fs::create_dir_all(&dir);
    dir.join(name)
}

fn load_settings(app: &AppHandle) -> Settings {
    fs::read_to_string(cfg_path(app, "settings.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

// Every webview in the app must be created with identical browser arguments,
// otherwise WebView2 refuses to share one browser process.
fn browser_args(s: &Settings) -> String {
    let mut a = String::from("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection");
    if s.claude {
        a.push_str(&format!(" --remote-debugging-port={CLAUDE_PORT} --remote-debugging-address=127.0.0.1"));
    }
    a
}

fn is_tab(label: &str) -> bool {
    label.starts_with("tab-") || label.starts_with("reader-")
}

// Place the chrome over the whole window and the active tab over the content area.
fn layout(app: &AppHandle) {
    let Some(win) = app.get_window("main") else { return };
    let (Ok(size), Ok(scale)) = (win.inner_size(), win.scale_factor()) else { return };
    let (w, h) = (size.width as f64 / scale, size.height as f64 / scale);
    let ui = app.state::<Mutex<Ui>>();
    let ui = ui.lock().unwrap();
    for wv in win.webviews() {
        let label = wv.label().to_string();
        if label == "chrome" {
            let _ = wv.set_position(LogicalPosition::new(0.0, 0.0));
            let _ = wv.set_size(LogicalSize::new(w, h));
        } else if is_tab(&label) {
            if ui.active.as_deref() == Some(label.as_str()) {
                let x = if ui.panel_open { PANEL.min(w * 0.86) } else { 0.0 };
                let _ = wv.set_position(LogicalPosition::new(x, TOP));
                let _ = wv.set_size(LogicalSize::new((w - x).max(50.0), (h - TOP - BOTTOM).max(50.0)));
                let _ = wv.show();
            } else {
                let _ = wv.hide();
            }
        }
    }
}

#[cfg(windows)]
fn tune_webview(wv: &tauri::Webview, active: bool, block_ads: bool) {
    let _ = wv.with_webview(move |pw| unsafe {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        use windows::core::Interface;
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        // Hidden tabs are asked to give memory back; the visible one runs normally.
        if let Ok(c19) = core.cast::<ICoreWebView2_19>() {
            let level = if active { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW };
            let _ = c19.SetMemoryUsageTargetLevel(level);
        }
        if !block_ads {
            return;
        }
        // Website passwords live in Gateway when it is installed (LOGIN_JS saves and fills them);
        // only without Gateway does WebView2 keep them itself, the way Edge does.
        if let Ok(settings) = core.Settings() {
            if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
                let _ = s4.SetIsPasswordAutosaveEnabled(!gateway_client::installed());
                let _ = s4.SetIsGeneralAutofillEnabled(true);
            }
        }
        // Edge's own strict tracker list blocks most advertising networks.
        if let Ok(c13) = core.cast::<ICoreWebView2_13>() {
            if let Ok(profile) = c13.Profile() {
                if let Ok(p3) = profile.cast::<ICoreWebView2Profile3>() {
                    let _ = p3.SetPreferredTrackingPreventionLevel(COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT);
                }
            }
        }
        // Our own short list on top, refused before the request leaves the computer.
        let env = pw.environment();
        let _ = core.AddWebResourceRequestedFilter(windows::core::w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
        let mut token = Default::default();
        let _ = core.add_WebResourceRequested(
            &webview2_com::WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let req = args.Request()?;
                let mut uri = windows::core::PWSTR::null();
                req.Uri(&mut uri)?;
                let uri = webview2_com::take_pwstr(uri);
                if is_ad(&uri) {
                    let resp = env.CreateWebResourceResponse(
                        None::<&windows::Win32::System::Com::IStream>,
                        403,
                        windows::core::w!("Blocked"),
                        windows::core::w!(""),
                    )?;
                    args.SetResponse(&resp)?;
                }
                Ok(())
            })),
            &mut token,
        );
    });
}
// ---- Glass look.
// The bars are see-through and Windows blurs what is behind the window (acrylic); web pages stay solid.
// One shared on/off setting for the whole family of apps: HKCU\Software\Kushilov\Shared, value "Glass"
// (1 or 0, missing = on). Manager is the only app that writes it. Browser reads it when it starts and each
// time its window comes to the front; there is no timer. Glass is also off while Battery saver is on,
// while Windows' own "Transparency effects" are off, and before Windows 11.
#[cfg(windows)]
mod glass {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use winreg::{enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE}, RegKey};

    #[repr(C)]
    struct PowerStatus { ac: u8, flag: u8, percent: u8, saver: u8, life: u32, full: u32 }
    #[repr(C)]
    struct Accent { state: i32, flags: i32, color: u32, anim: i32 }
    #[repr(C)]
    struct Wca { attr: i32, data: *mut c_void, size: usize }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemPowerStatus(s: *mut PowerStatus) -> i32;
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetWindowLongPtrW(h: *mut c_void, i: i32) -> isize;
        fn SetWindowLongPtrW(h: *mut c_void, i: i32, v: isize) -> isize;
        fn SetWindowPos(h: *mut c_void, after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, f: u32) -> i32;
    }

    /// Windows refused the blur once: stay solid until the next start.
    static REFUSED: AtomicBool = AtomicBool::new(false);

    fn dword(key: &str, name: &str) -> Option<u32> {
        RegKey::predef(HKEY_CURRENT_USER).open_subkey(key).ok()?.get_value::<u32, _>(name).ok()
    }

    fn windows11() -> bool { build() >= 22000 }

    fn saver() -> bool {
        let mut s = PowerStatus { ac: 0, flag: 0, percent: 0, saver: 0, life: 0, full: 0 };
        unsafe { GetSystemPowerStatus(&mut s) != 0 && s.saver == 1 }
    }

    /// Should the window be glass right now?
    pub fn wanted() -> bool {
        if REFUSED.load(Ordering::Relaxed) { return false; }
        // Testing only: BROWSER_GLASS=on or off overrides the shared setting, without writing anything.
        match std::env::var("BROWSER_GLASS").as_deref() { Ok("on") => return true, Ok("off") => return false, _ => {} }
        dword(r"Software\Kushilov\Shared", "Glass").map_or(true, |v| v != 0)
            && windows11() && !saver()
            && dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "EnableTransparency").map_or(true, |v| v != 0)
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: *mut c_void, attr: u32, value: *const c_void, size: u32) -> i32;
        fn DwmExtendFrameIntoClientArea(hwnd: *mut c_void, margins: *const [i32; 4]) -> i32;
    }

    fn build() -> u32 {
        RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").ok()
            .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber").ok())
            .and_then(|b| b.trim().parse::<u32>().ok()).unwrap_or(0)
    }

    /// The older way (what Manager and Hub use on their plain windows). On a normal window with a title bar it
    /// left a strip at the left edge unblurred when maximised, so it is only the fallback here.
    unsafe fn accent(hwnd: *mut c_void, on: bool) -> bool {
        let user: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        let f = GetProcAddress(GetModuleHandleW(user.as_ptr()), b"SetWindowCompositionAttribute\0".as_ptr());
        if f.is_null() { return false; }
        let f: unsafe extern "system" fn(*mut c_void, *mut Wca) -> i32 = std::mem::transmute(f);
        let mut a = Accent { state: if on { 4 } else { 0 }, flags: 0, color: if on { 0x80u32 << 24 | 24 << 16 | 28 << 8 | 30 } else { 0 }, anim: 0 };
        let mut d = Wca { attr: 19, data: &mut a as *mut Accent as *mut c_void, size: std::mem::size_of::<Accent>() };
        f(hwnd, &mut d) != 0
    }

    /// Turns the blur behind the window on or off. False when Windows says no.
    /// Windows 11 22H2 and later: the system's own acrylic backdrop for app windows, in its dark form.
    /// Earlier Windows 11: the accent method with the family tint (30, 28, 24 at half strength).
    pub fn apply(hwnd: *mut c_void, on: bool) -> bool {
        // Testing only: BROWSER_GLASS_MODE = accent | backdrop | backdrop-noextend picks the method on the laptop.
        let mode = std::env::var("BROWSER_GLASS_MODE").unwrap_or_default();
        let backdrop = match mode.as_str() { "accent" => false, "backdrop" | "backdrop-noextend" => true, _ => build() >= 22523 };
        unsafe {
            let ok = if backdrop {
                let (dark, kind): (u32, u32) = (1, if on { 3 } else { 1 });   // 3 = acrylic, 1 = none
                if on { DwmSetWindowAttribute(hwnd, 20, &dark as *const u32 as *const c_void, 4); }
                // 2.5.0 on Windows: stretching the glass under the whole window also brought back Windows' own
                // caption: a band in the accent colour and faint second min/max/close buttons. So while glass is on
                // the caption gets no colour (35 = none) and the window drops its system-menu style, which is what
                // makes Windows draw those buttons. Alt+F4 and Windows+arrows still work.
                let caption: u32 = if on { 0xFFFF_FFFE } else { 0xFFFF_FFFF };
                DwmSetWindowAttribute(hwnd, 35, &caption as *const u32 as *const c_void, 4);
                let style = GetWindowLongPtrW(hwnd, -16);
                let want = if on { style & !0x0008_0000 } else { style | 0x0008_0000 };   // WS_SYSMENU
                if want != style { SetWindowLongPtrW(hwnd, -16, want); SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, 0x0027); }
                let extend = on && mode != "backdrop-noextend";
                let m: [i32; 4] = if extend { [-1, -1, -1, -1] } else { [0, 0, 0, 0] };
                DwmExtendFrameIntoClientArea(hwnd, &m);
                DwmSetWindowAttribute(hwnd, 38, &kind as *const u32 as *const c_void, 4) == 0
            } else {
                accent(hwnd, on)
            };
            if on && !ok { REFUSED.store(true, Ordering::Relaxed); }
            ok
        }
    }
}

/// Reads the shared setting, switches the blur to match, and tells the bars which look to draw.
#[cfg(windows)]
fn refresh_glass(app: &AppHandle, force_tell: bool) {
    let Some(win) = app.get_window("main") else { return };
    let Ok(hwnd) = win.hwnd() else { return };
    let mut want = glass::wanted();
    let ui = app.state::<Mutex<Ui>>();
    let was = ui.lock().unwrap().glass;
    if want != was || force_tell {
        if want && !glass::apply(hwnd.0 as *mut std::ffi::c_void, true) { want = false; }
        if !want { glass::apply(hwnd.0 as *mut std::ffi::c_void, false); }
        let theme = { let mut u = ui.lock().unwrap(); u.glass = want; u.settings.theme.clone() };
        if !want { apply_theme(app, &theme); }   // the title bar goes back to the chosen light or dark
        let _ = app.emit_to("chrome", "glass", want);
    }
}
#[cfg(not(windows))]
fn refresh_glass(_app: &AppHandle, _force_tell: bool) {}

#[tauri::command]
fn glass_state(app: AppHandle) -> bool {
    app.state::<Mutex<Ui>>().lock().unwrap().glass
}

// The window has no Windows title strip (his "Mac way", 18/12): the bar carries its own
// minimise, maximise and close buttons, and dragging the bar moves the window.
#[tauri::command]
fn win_ctl(app: AppHandle, what: String) {
    let Some(w) = app.get_window("main") else { return };
    match what.as_str() {
        "min" => { let _ = w.minimize(); }
        "max" => { if w.is_maximized().unwrap_or(false) { let _ = w.unmaximize(); } else { let _ = w.maximize(); } }
        "close" => { let _ = w.close(); }
        "drag" => { let _ = w.start_dragging(); }
        _ => {}
    }
}

/// Is our window the one in front? (Focus moving into a web page inside the window still counts as in front.)
#[cfg(windows)]
fn win_active(app: &AppHandle) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut std::ffi::c_void;
        fn GetAncestor(h: *mut std::ffi::c_void, flags: u32) -> *mut std::ffi::c_void;
    }
    let Some(hwnd) = app.get_window("main").and_then(|w| w.hwnd().ok()) else { return true };
    unsafe { let fg = GetForegroundWindow(); !fg.is_null() && GetAncestor(fg, 2) == hwnd.0 as *mut std::ffi::c_void }
}
#[cfg(not(windows))]
fn win_active(app: &AppHandle) -> bool { app.get_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(true) }

#[tauri::command]
fn win_active_now(app: AppHandle) -> bool { win_active(&app) }

#[tauri::command]
fn win_maxed(app: AppHandle) -> bool { app.get_window("main").and_then(|w| w.is_maximized().ok()).unwrap_or(false) }

// Light or dark for everything: the browser's own screens, the book reader
// and every website that offers a dark version.
#[cfg(windows)]
fn apply_theme(app: &AppHandle, theme: &str) {
    let win_theme = match theme { "light" => Some(tauri::Theme::Light), "dark" => Some(tauri::Theme::Dark), _ => None };
    if let Some(w) = app.get_window("main") {
        let _ = w.set_theme(win_theme);
    }
    let Some(chrome) = app.get_webview("chrome") else { return };
    let theme = theme.to_string();
    let _ = chrome.with_webview(move |pw| unsafe {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        use windows::core::Interface;
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        let Ok(c13) = core.cast::<ICoreWebView2_13>() else { return };
        let Ok(profile) = c13.Profile() else { return };
        let scheme = match theme.as_str() {
            "light" => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
            "dark" => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
            _ => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO,
        };
        let _ = profile.SetPreferredColorScheme(scheme);
    });
}
#[cfg(not(windows))]
fn apply_theme(_app: &AppHandle, _theme: &str) {}

// ---- Downloads.
// WebView2 saves each download to the Windows Downloads folder as usual; we hide its own
// pop-up and report progress to the bar instead. Only a small record per download is kept.
#[derive(Serialize, Clone)]
struct Download {
    id: u32,
    tab: String,
    url: String,
    path: String,
    state: &'static str, // "progress", "done", "cancelled" or "failed"
    received: i64,
    total: i64, // -1 when the site does not say
}

#[cfg(windows)]
thread_local! {
    // Live downloads, kept on the main thread where WebView2 objects must stay.
    static DOWNLOADS: std::cell::RefCell<std::collections::HashMap<u32, (webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2DownloadOperation, std::time::Instant)>> = Default::default();
}

#[cfg(windows)]
fn hook_downloads(app: &AppHandle, wv: &tauri::Webview) {
    let (app, tab) = (app.clone(), wv.label().to_string());
    let _ = wv.with_webview(move |pw| unsafe {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        use windows::core::Interface;
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        let Ok(c4) = core.cast::<ICoreWebView2_4>() else { return };
        let mut token = Default::default();
        let _ = c4.add_DownloadStarting(
            &webview2_com::DownloadStartingEventHandler::create(Box::new(move |_, args| {
                static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
                let Some(args) = args else { return Ok(()) };
                args.SetHandled(true)?; // no Edge-style download pop-up; our bar shows it
                let op = args.DownloadOperation()?;
                let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut uri = windows::core::PWSTR::null();
                op.Uri(&mut uri)?;
                let mut path = windows::core::PWSTR::null();
                args.ResultFilePath(&mut path)?;
                let base = Download {
                    id, tab: tab.clone(), url: webview2_com::take_pwstr(uri), path: webview2_com::take_pwstr(path),
                    state: "progress", received: 0, total: -1,
                };
                let report = {
                    let app = app.clone();
                    move |op: &ICoreWebView2DownloadOperation, force: bool| -> windows::core::Result<()> {
                        let mut d = base.clone();
                        let mut st = COREWEBVIEW2_DOWNLOAD_STATE::default();
                        op.State(&mut st)?;
                        op.BytesReceived(&mut d.received)?;
                        let mut total = 0i64;
                        if op.TotalBytesToReceive(&mut total).is_ok() && total > 0 { d.total = total; }
                        let mut path = windows::core::PWSTR::null();
                        if op.ResultFilePath(&mut path).is_ok() { d.path = webview2_com::take_pwstr(path); }
                        let finished = st != COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS;
                        if st == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
                            d.state = "done";
                        } else if st == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
                            let mut why = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
                            let _ = op.InterruptReason(&mut why);
                            d.state = if why == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED { "cancelled" } else { "failed" };
                        }
                        // At most four progress updates a second, so a fast download costs nothing.
                        let send = DOWNLOADS.with(|m| {
                            let mut m = m.borrow_mut();
                            if finished {
                                m.remove(&d.id);
                                return true;
                            }
                            match m.get_mut(&d.id) {
                                Some((_, last)) if !force && last.elapsed().as_millis() < 250 => false,
                                Some((_, last)) => { *last = std::time::Instant::now(); true }
                                None => { m.insert(d.id, (op.clone(), std::time::Instant::now())); true }
                            }
                        });
                        if send {
                            let _ = app.emit_to("chrome", "download", d);
                        }
                        Ok(())
                    }
                };
                let report = std::rc::Rc::new(report);
                report(&op, true)?;
                let r1 = report.clone();
                let mut t = Default::default();
                op.add_BytesReceivedChanged(
                    &webview2_com::BytesReceivedChangedEventHandler::create(Box::new(move |op, _| {
                        if let Some(op) = op { r1(&op, false)?; }
                        Ok(())
                    })),
                    &mut t,
                )?;
                let r2 = report.clone();
                op.add_StateChanged(
                    &webview2_com::StateChangedEventHandler::create(Box::new(move |op, _| {
                        if let Some(op) = op { r2(&op, true)?; }
                        Ok(())
                    })),
                    &mut t,
                )?;
                Ok(())
            })),
            &mut token,
        );
    });
}
#[cfg(not(windows))]
fn hook_downloads(_app: &AppHandle, _wv: &tauri::Webview) {}

#[tauri::command]
fn cancel_download(app: AppHandle, id: u32) {
    #[cfg(windows)]
    let _ = app.run_on_main_thread(move || {
        let op = DOWNLOADS.with(|m| m.borrow().get(&id).map(|(op, _)| op.clone()));
        if let Some(op) = op {
            let _ = unsafe { op.Cancel() };
        }
    });
    #[cfg(not(windows))]
    let _ = (app, id);
}

// Our own Explorer app, when its "Open folders with Explorer" switch is on. That switch makes
// "ExplorerApp" the default action for folders (HKCU\Software\Classes\Directory\shell), and the
// action's command holds where Explorer is installed. Otherwise Windows File Explorer is used.
#[cfg(windows)]
fn explorer_app() -> Option<PathBuf> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let cu = RegKey::predef(HKEY_CURRENT_USER);
    let default: String = cu.open_subkey(r"Software\Classes\Directory\shell").ok()?.get_value("").ok()?;
    if default != "ExplorerApp" {
        return None;
    }
    let cmd: String = cu.open_subkey(r"Software\Classes\Directory\shell\ExplorerApp\command").ok()?.get_value("").ok()?;
    let exe = cmd.trim_start().strip_prefix('"')?.split('"').next()?;
    let exe = PathBuf::from(exe);
    exe.is_file().then_some(exe)
}

// Where our Explorer app (Database) is installed, whether or not it opens folders for
// Windows. Its installer always adds the "Open in Explorer app" right-click action.
#[cfg(windows)]
fn explorer_exe() -> Option<PathBuf> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let from_reg = || -> Option<PathBuf> {
        let cmd: String = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Classes\Directory\shell\ExplorerApp\command").ok()?.get_value("").ok()?;
        Some(PathBuf::from(cmd.trim_start().strip_prefix('"')?.split('"').next()?))
    };
    let usual = || std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Programs\Explorer\LeanExplorer.exe"));
    from_reg().filter(|p| p.is_file()).or_else(|| usual().filter(|p| p.is_file()))
}

// Show a folder: in our Explorer app when it is set to open folders, else in Windows File
// Explorer. `select` is a file inside it to highlight.
fn show_folder(dir: &std::path::Path, select: Option<&std::path::Path>) -> Result<(), String> {
    #[cfg(windows)]
    {
        if let Some(exe) = explorer_app() {
            // Explorer 0.28.3 and later open the folder with a given file selected.
            if std::process::Command::new(exe).arg(select.unwrap_or(dir)).spawn().is_ok() {
                return Ok(());
            }
        }
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer.exe");
        match select {
            Some(f) => cmd.raw_arg(format!("/select,\"{}\"", f.display())),
            None => cmd.raw_arg(format!("\"{}\"", dir.display())),
        };
        cmd.spawn().map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    let _ = (dir, select);
    Ok(())
}

// Open a finished download with its usual program, or show it in its folder.
#[tauri::command]
fn open_download(path: String, folder: bool) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.is_file() {
        return Err("The file has been moved or deleted".into());
    }
    if folder {
        return show_folder(p.parent().unwrap_or(p), Some(p));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe").raw_arg(format!("\"{path}\"")).spawn().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn open_downloads_folder(app: AppHandle) -> Result<(), String> {
    let dir = app.path().download_dir().map_err(|e| e.to_string())?;
    show_folder(&dir, None)
}

// ---- Uploads.
// WebView2 has no upload events, so a small script in each page (UPLOAD_JS) watches
// the ways a site sends files: XMLHttpRequest (real progress), fetch (start and end
// only) and plain forms (start, then the next page). It posts a short note to the
// browser, which passes it to the bar. Notes that are not ours are ignored.
#[cfg(windows)]
fn hook_uploads(app: &AppHandle, wv: &tauri::Webview) {
    let (app, tab) = (app.clone(), wv.label().to_string());
    let _ = wv.with_webview(move |pw| unsafe {
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        let mut token = Default::default();
        let _ = core.add_WebMessageReceived(
            &webview2_com::WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut json = windows::core::PWSTR::null();
                args.WebMessageAsJson(&mut json)?;
                let json = webview2_com::take_pwstr(json);
                if json.len() > 4096 || !json.contains("__browserUpload") {
                    return Ok(());
                }
                if let Ok(serde_json::Value::Object(mut m)) = serde_json::from_str::<serde_json::Value>(&json) {
                    if let Some(msg @ serde_json::Value::Object(_)) = m.remove("__browserUpload") {
                        let _ = app.emit_to("chrome", "upload", (tab.clone(), msg));
                    }
                }
                Ok(())
            })),
            &mut token,
        );
    });
}
#[cfg(not(windows))]
fn hook_uploads(_app: &AppHandle, _wv: &tauri::Webview) {}

// ---- Website logins (Browser 2.3, with Gateway 0.8).
// LOGIN_JS runs in the top page of every tab and sign-in pop-up. It tells Browser when you
// submit a username and password ("save"), and asks for saved logins when a sign-in box
// appears ("need"). Browser takes the website from WebView2 itself (never from the page),
// saves straight into Gateway (no question, a notice with Undo) and fills only logins saved
// for that website's main address. Only https pages (and this computer's own pages).
#[cfg(windows)]
fn hook_logins(app: &AppHandle, wv: &tauri::Webview) {
    let (app, wv2) = (app.clone(), wv.clone());
    let _ = wv.with_webview(move |pw| unsafe {
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        let mut token = Default::default();
        let _ = core.add_WebMessageReceived(
            &webview2_com::WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut json = windows::core::PWSTR::null();
                args.WebMessageAsJson(&mut json)?;
                let json = webview2_com::take_pwstr(json);
                if json.len() > 8192 || !json.contains("__browserLogin") { return Ok(()); }
                let mut src = windows::core::PWSTR::null();
                args.Source(&mut src)?;
                let src = webview2_com::take_pwstr(src);
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) else { return Ok(()) };
                login_message(&app, &wv2, &src, &v["__browserLogin"]);
                Ok(())
            })),
            &mut token,
        );
    });
}
#[cfg(not(windows))]
fn hook_logins(_app: &AppHandle, _wv: &tauri::Webview) {}

fn login_site_ok(src: &str) -> Option<url::Url> {
    let u = url::Url::parse(src).ok()?;
    let local = matches!(u.host_str(), Some("localhost") | Some("127.0.0.1"));
    (u.scheme() == "https" || (u.scheme() == "http" && local)).then_some(u)
}

fn login_message(app: &AppHandle, wv: &tauri::Webview, src: &str, m: &serde_json::Value) {
    let Some(u) = login_site_ok(src) else { return };
    let gw = app.state::<gateway_client::Gateway>().inner().clone();
    let (app, wv) = (app.clone(), wv.clone());
    let origin = u.origin().ascii_serialization();
    let host = u.host_str().unwrap_or("").to_string();
    match m["t"].as_str() {
        Some("need") => {
            tauri::async_runtime::spawn(async move {
                let Ok(list) = gw.logins(&origin).await else { return };
                if list.is_empty() { return; }
                // Fill only if the tab is still on the same website.
                if wv.url().ok().and_then(|x| x.host_str().map(String::from)).as_deref() != Some(host.as_str()) { return; }
                let data: Vec<_> = list.iter().map(|l| serde_json::json!({"username": l.username, "secret": l.secret})).collect();
                let _ = wv.eval(format!("window.__browserFill&&window.__browserFill({})", serde_json::Value::Array(data)));
            });
        }
        Some("save") => {
            let user = m["u"].as_str().unwrap_or("").trim().chars().take(200).collect::<String>();
            let pw = m["p"].as_str().unwrap_or("").to_string();
            if pw.is_empty() || pw.len() > 512 { return; }
            let tab = wv.label().to_string();
            tauri::async_runtime::spawn(async move {
                let site = host.trim_start_matches("www.").to_string();
                let it = gateway_client::PutItem { key: String::new(), name: site.clone(), group: "logins".into(), username: user, secret: pw, website: origin, notes: String::new() };
                let out = match gw.put_undoable(&it).await {
                    Ok((result, item)) => serde_json::json!({"tab": tab, "site": site, "result": result, "item": item}),
                    Err(e) if e.code == gateway_client::Code::NotInstalled => return,
                    Err(e) => serde_json::json!({"tab": tab, "site": site, "result": "error", "message": e.banner()}),
                };
                let _ = app.emit_to("chrome", "login-saved", out);
            });
        }
        _ => {}
    }
}

#[tauri::command]
async fn login_undo(app: AppHandle, item: String) -> Result<(), String> {
    let gw = app.state::<gateway_client::Gateway>().inner().clone();
    gw.undo(&item).await.map_err(|e| e.banner())
}

// Saves what you type on sign-in, sign-up and change-password pages, and fills saved logins.
// Top page only. Passwords are never kept in the page beyond filling the box.
const LOGIN_JS: &str = r#"(()=>{if(window.top!==window||window.__browserLogin)return;Object.defineProperty(window,'__browserLogin',{value:1});
const say=m=>{try{window.chrome.webview.postMessage({__browserLogin:m})}catch(e){}};
const vis=el=>el&&el.getClientRects().length>0&&!el.disabled&&!el.readOnly;
const pws=()=>[...document.querySelectorAll('input[type=password]')].filter(vis);
const isNew=el=>/new-password/.test(el&&el.autocomplete||'');
const USER='input[autocomplete~=username],input[autocomplete~=email],input[type=email],input[name*=user i],input[name*=email i],input[name*=login i],input[id*=user i],input[id*=email i],input[id*=login i],input[type=text],input[type=tel]';
const userField=root=>[...(root||document).querySelectorAll(USER)].filter(vis)[0]||null;
const K='__browserUser',remember=v=>{try{if(v)sessionStorage.setItem(K,v)}catch(e){}},recall=()=>{try{return sessionStorage.getItem(K)||''}catch(e){return ''}};
addEventListener('change',e=>{const el=e.target;if(el&&el.tagName==='INPUT'&&el.type!=='password'&&el===userField(el.form||document))remember(el.value.trim())},true);
let sent='';
const capture=()=>{const P=pws().filter(p=>p.value);if(!P.length)return;
 const uf=userField(P[0].form||document),user=(uf&&uf.value.trim())||recall();if(uf&&uf.value.trim())remember(uf.value.trim());
 let pw=P[0].value,c=false;
 if(P.length>=2){const v=P.map(p=>p.value),dup=v.find((x,i)=>v.indexOf(x)!==i),nw=P.find(isNew);pw=(nw&&nw.value)||dup||v[v.length-1];c=P.length>=3||P.some(p=>/current-password/.test(p.autocomplete||''))}
 const sig=user+'\n'+pw;if(sig===sent)return;sent=sig;say({t:'save',u:user,p:pw,c})};
addEventListener('submit',capture,true);
addEventListener('keydown',e=>{if(e.key==='Enter'&&e.target&&e.target.tagName==='INPUT')capture()},true);
addEventListener('click',e=>{const b=e.target&&e.target.closest&&e.target.closest('button,input[type=submit],[role=button]');if(b)capture()},true);
addEventListener('pagehide',capture);
let asked='';
const ask=()=>{const P=pws(),kind=P.length?(P.some(isNew)?'':'pw'+P.length):(document.querySelector('input[autocomplete~=username],input[type=email]')?'user':'');if(!kind||kind===asked)return;asked=kind;say({t:'need'})};
const setv=(el,v)=>{if(!el||el.value||!v)return;Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(el,v);el.dispatchEvent(new Event('input',{bubbles:true}));el.dispatchEvent(new Event('change',{bubbles:true}))};
Object.defineProperty(window,'__browserFill',{value:list=>{if(!Array.isArray(list)||!list.length)return;
 const P=pws().filter(p=>!isNew(p)),uf=userField(P[0]&&P[0].form||document),typed=((uf&&uf.value)||recall()).trim().toLowerCase();
 const pick=list.find(l=>typed&&String(l.username).toLowerCase()===typed)||list[0];
 if(uf&&uf.type!=='password')setv(uf,pick.username);
 if(P.length===1)setv(P[0],pick.secret)}});
let t=0;const later=()=>{if(!t)t=setTimeout(()=>{t=0;ask()},400)};
document.addEventListener('DOMContentLoaded',later);addEventListener('load',later);
new MutationObserver(later).observe(document,{childList:true,subtree:true,attributes:true,attributeFilter:['type','style','class','hidden']});
})();"#;

// ---- Attaching files.
// When a page asks for files (an "attach" or "upload" button, or a click on a drop area),
// WebView2 is told through its developer protocol to hand the request to us instead of
// showing Windows' Open box. Database (our Explorer app) opens in pick mode; the files
// chosen there go straight into the page's file box, as if picked in Windows' box. If
// Database is not installed (or too old to pick), Windows' Open box is shown instead.
// No polling: nothing runs until a page asks for files. Pages cannot reach the app.
#[cfg(windows)]
fn intercept_chooser(wv: &tauri::Webview, on: bool) {
    let _ = wv.with_webview(move |pw| unsafe {
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        let done = || webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
        if on {
            let _ = core.CallDevToolsProtocolMethod(windows::core::w!("Page.enable"), windows::core::w!("{}"), &done());
        }
        let params = if on { windows::core::w!(r#"{"enabled":true}"#) } else { windows::core::w!(r#"{"enabled":false}"#) };
        let _ = core.CallDevToolsProtocolMethod(windows::core::w!("Page.setInterceptFileChooserDialog"), params, &done());
    });
}
#[cfg(not(windows))]
fn intercept_chooser(_wv: &tauri::Webview, _on: bool) {}

#[cfg(windows)]
fn hook_file_chooser(app: &AppHandle, wv: &tauri::Webview) {
    let (app, tab) = (app.clone(), wv.label().to_string());
    let on = app.state::<Mutex<Ui>>().lock().unwrap().settings.pick_db;
    intercept_chooser(wv, on);
    let _ = wv.with_webview(move |pw| unsafe {
        let Ok(core) = pw.controller().CoreWebView2() else { return };
        let Ok(rx) = core.GetDevToolsProtocolEventReceiver(windows::core::w!("Page.fileChooserOpened")) else { return };
        let mut token = Default::default();
        let _ = rx.add_DevToolsProtocolEventReceived(
            &webview2_com::DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut json = windows::core::PWSTR::null();
                args.ParameterObjectAsJson(&mut json)?;
                let v: serde_json::Value = serde_json::from_str(&webview2_com::take_pwstr(json)).unwrap_or_default();
                let Some(node) = v["backendNodeId"].as_i64() else { return Ok(()) };
                let multiple = v["mode"] == "selectMultiple";
                let (app, tab) = (app.clone(), tab.clone());
                // Waits for the person on its own thread; the window stays responsive.
                std::thread::spawn(move || {
                    let files = pick_files(&app, multiple);
                    if files.is_empty() {
                        return; // cancelled: the page is left as it was
                    }
                    if let Some(wv) = app.get_webview(&tab) {
                        let params = serde_json::json!({ "backendNodeId": node, "files": files }).to_string();
                        let _ = wv.with_webview(move |pw| {
                            let Ok(core) = pw.controller().CoreWebView2() else { return };
                            let done = webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
                            let _ = core.CallDevToolsProtocolMethod(
                                windows::core::w!("DOM.setFileInputFiles"),
                                &windows::core::HSTRING::from(params),
                                &done,
                            );
                        });
                    }
                });
                Ok(())
            })),
            &mut token,
        );
    });
}
#[cfg(not(windows))]
fn hook_file_chooser(_app: &AppHandle, _wv: &tauri::Webview) {}

// Database in pick mode first; Windows' Open box when Database can't be used.
#[cfg(windows)]
fn pick_files(app: &AppHandle, multiple: bool) -> Vec<String> {
    if let Some(exe) = explorer_exe() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let out = std::env::temp_dir().join(format!("browser-pick-{stamp}.txt"));
        let mut cmd = std::process::Command::new(exe);
        // One argument starting with "--", so a Database too old to pick ignores it.
        cmd.arg(format!("--pick={}", out.display()));
        if multiple {
            cmd.arg("--multiple");
        }
        if let Ok(mut child) = cmd.spawn() {
            let _ = child.wait();
            let text = fs::read_to_string(&out).unwrap_or_default();
            let _ = fs::remove_file(&out);
            let mut lines = text.lines();
            match lines.next() {
                Some("#ok") => return lines.filter(|l| !l.trim().is_empty() && std::path::Path::new(l).is_file()).map(String::from).collect(),
                Some("#cancel") => return Vec::new(),
                _ => {} // Database closed without answering (too old, or it failed): Windows' box
            }
        }
    }
    use tauri_plugin_dialog::DialogExt;
    let mut d = app.dialog().file();
    if let Some(w) = app.get_window("main") {
        d = d.set_parent(&w);
    }
    let paths = if multiple { d.blocking_pick_files().unwrap_or_default() } else { d.blocking_pick_file().into_iter().collect() };
    paths.into_iter().filter_map(|f| f.into_path().ok()).map(|p| p.to_string_lossy().into_owned()).collect()
}

// Stop an upload the page started with XMLHttpRequest (the only kind a page can stop cleanly).
#[tauri::command]
fn cancel_upload(app: AppHandle, tab: String, id: String) {
    if let Some(wv) = app.get_webview(&tab) {
        let id = serde_json::Value::String(id);
        let _ = wv.eval(format!("window.__browserUpCancel&&window.__browserUpCancel({id})"));
    }
}

// Runs in every page and frame. Only bodies that carry a file (or 64 KB or more of
// raw data) count as uploads, so ordinary page traffic is left alone. Frames pass
// their notes to the top page, which hands them to the browser.
const UPLOAD_JS: &str = r#"(()=>{if(window.__browserUp)return;Object.defineProperty(window,'__browserUp',{value:1});
const TOP=window.top===window,D=Math.random().toString(36).slice(2,10),MIN=65536;let N=0;
const tell=m=>{try{window.chrome.webview.postMessage({__browserUpload:m})}catch(e){}};
const post=m=>{m.d=D;m.f=TOP?1:0;try{if(TOP)tell(m);else window.top.postMessage({__browserUpload:m},'*')}catch(e){}};
if(TOP)addEventListener('message',e=>{const m=e.data&&e.data.__browserUpload;if(m&&typeof m==='object'&&e.source!==window){m.f=0;tell(m)}});
const host=u=>{try{return new URL(u,location.href).host}catch(e){return ''}};
const same=u=>{try{return new URL(u,location.href).origin===location.origin}catch(e){return false}};
const info=b=>{try{if(!b)return null;
 if(b instanceof File)return {s:b.size,n:b.name};
 if(b instanceof Blob)return b.size>=MIN?{s:b.size,n:''}:null;
 if(b instanceof FormData){let s=0,f=0;const n=[];for(const [,v] of b){if(v instanceof Blob){if(v.size){f=1;s+=v.size;if(v.name&&v.name!=='blob')n.push(v.name)}}else s+=String(v).length}return f&&(n.length||s>=MIN)?{s,n:n.join(', ')}:null}
 if(b instanceof ArrayBuffer||ArrayBuffer.isView(b))return b.byteLength>=MIN?{s:b.byteLength,n:''}:null;
 if(typeof b==='string')return b.length>=1048576?{s:b.length,n:''}:null}catch(e){}return null};
const live=new Map();
Object.defineProperty(window,'__browserUpCancel',{value:id=>{const x=live.get(id);if(x){x.__bu_c=1;x.abort()}}});
const XP=XMLHttpRequest.prototype,xOpen=XP.open,xSend=XP.send,UP=XMLHttpRequestUpload.prototype,uAdd=UP.addEventListener;
UP.addEventListener=function(t){if(t==='progress'||t==='load'||t==='loadstart')this.__bu_l=1;return uAdd.apply(this,arguments)};
XP.open=function(m,u){this.__bu_u=String(u);return xOpen.apply(this,arguments)};
XP.send=function(b){const f=info(b);if(f){const x=this,id=D+'.'+(++N);let last=0,done=false;
 // Listening to upload progress makes a cross-site request ask permission first, which some
 // servers refuse. So progress is read only from the same site, or where the site listens itself.
 const watch=same(x.__bu_u)||x.upload.__bu_l||x.upload.onprogress;
 post({t:'start',i:id,s:f.s,n:f.n,k:watch?'xhr':'fetch',h:host(x.__bu_u)});live.set(id,x);
 if(watch){uAdd.call(x.upload,'progress',e=>{const now=Date.now();if(now-last<250)return;last=now;post({t:'prog',i:id,l:e.loaded,s:e.lengthComputable?e.total:f.s})});
  uAdd.call(x.upload,'load',()=>post({t:'sent',i:id}))}
 x.addEventListener('loadend',()=>{if(done)return;done=true;live.delete(id);post({t:'end',i:id,ok:x.status>=200&&x.status<400,w:x.__bu_c?'cancelled':x.status?'the site answered '+x.status:'connection lost'})})}
 return xSend.apply(this,arguments)};
const F=window.fetch;
if(F)window.fetch=function(input,init){const f=info(init&&init.body);if(!f)return F.apply(this,arguments);
 const id=D+'.'+(++N),u=typeof input==='string'||input instanceof URL?String(input):input&&input.url;
 post({t:'start',i:id,s:f.s,n:f.n,k:'fetch',h:host(u)});
 const p=F.apply(this,arguments);
 p.then(r=>post({t:'end',i:id,ok:r.ok,w:'the site answered '+r.status}),e=>post({t:'end',i:id,ok:false,w:e&&e.name==='AbortError'?'cancelled':'connection lost'}));
 return p};
const form=fm=>{if(!(fm instanceof HTMLFormElement)||(fm.method||'').toLowerCase()!=='post')return;let s=0;const n=[];
 for(const el of fm.querySelectorAll('input[type=file]'))for(const f of el.files||[]){s+=f.size;n.push(f.name)}
 if(!n.length)return;const id=D+'.'+(++N);post({t:'start',i:id,s,n:n.join(', '),k:'form',h:host(fm.action)});
 const tg=fm.target;if(tg&&!/^_(self|top|parent|blank)$/.test(tg)){const fr=document.querySelector('iframe[name="'+CSS.escape(tg)+'"]');if(fr)fr.addEventListener('load',()=>post({t:'end',i:id,ok:true}),{once:true})}};
addEventListener('submit',e=>{if(!e.defaultPrevented)form(e.target)});
const fSubmit=HTMLFormElement.prototype.submit;HTMLFormElement.prototype.submit=function(){form(this);return fSubmit.apply(this,arguments)};
const pick=fs=>{if(!fs||!fs.length)return;let s=0;const n=[];for(const f of fs){s+=f.size;n.push(f.name)}post({t:'pick',s,c:n.length,n:n.slice(0,3).join(', ')+(n.length>3?' and '+(n.length-3)+' more':'')})};
addEventListener('change',e=>{const el=e.composedPath()[0];if(el&&el.type==='file')pick(el.files)},true);
addEventListener('drop',e=>pick(e.dataTransfer&&e.dataTransfer.files),true);
addEventListener('pagehide',()=>post({t:'gone'}));
})();"#;

#[cfg(not(windows))]
fn tune_webview(_wv: &tauri::Webview, _active: bool, _block_ads: bool) {}

const AD_HOSTS: &[&str] = &[
    "doubleclick.net", "googlesyndication.com", "googleadservices.com", "adservice.google.com",
    "pagead2.googlesyndication.com", "googletagservices.com", "adnxs.com", "amazon-adsystem.com",
    "taboola.com", "outbrain.com", "criteo.com", "criteo.net", "rubiconproject.com", "pubmatic.com",
    "openx.net", "casalemedia.com", "scorecardresearch.com", "moatads.com", "quantserve.com",
    "adsrvr.org", "advertising.com", "yieldmo.com", "sharethrough.com", "teads.tv", "smartadserver.com",
    "media.net", "revcontent.com", "mgid.com", "zemanta.com", "adform.net", "bidswitch.net",
    "contextweb.com", "33across.com", "indexww.com", "lijit.com", "sovrn.com", "gumgum.com",
    "triplelift.com", "3lift.com", "adroll.com", "ads-twitter.com", "ads.linkedin.com", "connect.facebook.net",
    "hotjar.com", "popads.net", "propellerads.com", "exoclick.com", "onesignal.com", "pushcrew.com",
];

fn is_ad(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return false };
    let Some(host) = u.host_str() else { return false };
    AD_HOSTS.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

// Runs inside every web page: hides leftover ad slots, cookie and sign-up nags,
// and (when switched on) shows the text in Times New Roman.
fn page_script(tnr: bool) -> String {
    let css = "ins.adsbygoogle,[id^='google_ads'],[id^='div-gpt-ad'],[class*='ad-slot'],[class*='AdSlot'],[data-ad-slot],[aria-label='Advertisement'],\
         iframe[src*='doubleclick'],iframe[src*='googlesyndication'],[id*='taboola'],[class*='taboola'],[class*='outbrain'],\
         [id*='onetrust-banner'],#credential_picker_container,[class*='newsletter-popup'],[class*='signup-modal']{display:none!important}";
    let tnr_css = if tnr { TNR_CSS } else { "" };
    format!("(()=>{{const css={css:?},tnr={tnr_css:?};{PAGE_JS}}})();{UPLOAD_JS}{LOGIN_JS}")
}

// Times New Roman for reading text only: article paragraphs and the headings,
// lists and quotes around them. Menus, buttons, panels and icons keep the
// website's own look. PAGE_JS marks reading text with data-browser-read.
const TNR_CSS: &str = "[data-browser-read],[data-browser-read] *:not(i):not(svg):not(svg *):not(math):not(math *):not(code):not(pre):not(kbd):not(samp)\
:not([class*='icon' i]):not([class*='symbol' i]):not([class*='material' i]):not([class*='glyph' i]):not([class*='fa-'])\
{font-family:'Times New Roman',Times,serif!important}";

// Adds the style sheet, then (with Times New Roman on) finds reading text: a
// paragraph of 80 or more characters outside menus, headers and buttons. Where a
// block holds two or more such paragraphs, its headings, lists, quotes and
// captions join in. Pages that load more text later are checked again.
const PAGE_JS: &str = r#"const add=()=>{if(document.getElementById('__browser_css'))return;const s=document.createElement('style');s.id='__browser_css';s.textContent=css+tnr;(document.head||document.documentElement).appendChild(s)};
if(document.documentElement)add();document.addEventListener('DOMContentLoaded',add);
if(!tnr)return;
const R='data-browser-read',UI='nav,header,footer,aside,button,form,menu,[role=navigation],[role=menu],[role=menubar],[role=toolbar],[role=button],[role=tab],[role=tablist],[role=dialog],[contenteditable=true]';
const scan=()=>{if(!document.body)return;const blocks=new Map();
for(const p of document.body.querySelectorAll('p,blockquote')){if(p.textContent.trim().length<80||p.closest(UI))continue;if(!p.hasAttribute(R))p.setAttribute(R,'');const b=p.parentElement;if(b)blocks.set(b,(blocks.get(b)||0)+1)}
for(const [b,n] of blocks){if(n<2)continue;const root=b.closest('article,[itemprop=articleBody]')||b;for(const e of root.querySelectorAll('h1,h2,h3,h4,h5,h6,p,li,blockquote,figcaption,dd,dt'))if(!e.hasAttribute(R)&&!e.closest(UI))e.setAttribute(R,'')}};
let t=0;const later=()=>{if(!t)t=setTimeout(()=>{t=0;scan()},300)};
document.addEventListener('DOMContentLoaded',scan);addEventListener('load',scan);
new MutationObserver(ms=>{for(const m of ms)for(const n of m.addedNodes)if(n.nodeType===1&&!n.id?.startsWith('__browser')){later();return}}).observe(document,{childList:true,subtree:true});"#;

#[tauri::command]
async fn open_tab(app: AppHandle, label: String, url: String, active: bool) -> Result<(), String> {
    let win = app.get_window("main").ok_or("no window")?;
    if app.get_webview(&label).is_some() {
        return Ok(());
    }
    let (args, tnr) = {
        let ui = app.state::<Mutex<Ui>>();
        let ui = ui.lock().unwrap();
        (ui.args.clone(), ui.settings.tnr)
    };
    let target = if label.starts_with("reader-") {
        WebviewUrl::App(format!("reader.html#{}", urlencode(&url)).into())
    } else {
        WebviewUrl::External(url.parse().map_err(|e: url::ParseError| e.to_string())?)
    };
    let (a1, a2, a3, l1, l2, l3) = (app.clone(), app.clone(), app.clone(), label.clone(), label.clone(), label.clone());
    // Tauri's own file-drop handler would swallow drag and drop inside web pages.
    let mut b = WebviewBuilder::new(&label, target)
        .additional_browser_args(&args)
        .disable_drag_drop_handler()
        .on_document_title_changed(move |_, title| {
            let _ = a1.emit_to("chrome", "tab-title", (l1.clone(), title));
        })
        .on_page_load(move |w, p| {
            if p.event() == PageLoadEvent::Started && w.label().starts_with("tab-") {
                let on = a2.state::<Mutex<Ui>>().lock().unwrap().settings.pick_db;
                intercept_chooser(&w, on);
            }
            let state = if p.event() == PageLoadEvent::Finished { "done" } else { "loading" };
            let _ = a2.emit_to("chrome", "tab-url", (l2.clone(), p.url().to_string(), state));
        })
        .on_new_window(move |u, features| {
            // Sign-in pop-ups (Microsoft, Google...) must stay linked to the page that
            // opened them, or the page never hears back. Everything else opens as a tab.
            if is_popup(&u, &features) {
                if let Some(window) = popup_window(&a3, &u, features) {
                    return NewWindowResponse::Create { window };
                }
            }
            let _ = a3.emit_to("chrome", "new-tab", (l3.clone(), u.to_string()));
            NewWindowResponse::Deny
        });
    if label.starts_with("tab-") {
        b = b.initialization_script(page_script(tnr));
    }
    let wv = win
        .add_child(b, LogicalPosition::new(0.0, TOP), LogicalSize::new(100.0, 100.0))
        .map_err(|e| e.to_string())?;
    tune_webview(&wv, active, label.starts_with("tab-"));
    if label.starts_with("tab-") {
        hook_downloads(&app, &wv);
        hook_uploads(&app, &wv);
        hook_logins(&app, &wv);
        hook_file_chooser(&app, &wv);
    }
    if active {
        app.state::<Mutex<Ui>>().lock().unwrap().active = Some(label);
    }
    layout(&app);
    Ok(())
}

// A page asked for a real pop-up window: a sign-in page, a sized window
// (window.open with width/height), or a blank window the page fills in itself
// (Microsoft's sign-in library opens about:blank first). Plain "open in new tab"
// links have none of these and stay tabs.
fn is_popup(url: &url::Url, features: &tauri::webview::NewWindowFeatures) -> bool {
    const SIGN_IN: [&str; 7] = [
        "login.microsoftonline.com", "login.live.com", "login.microsoft.com", "login.windows.net",
        "accounts.google.com", "appleid.apple.com", "auth0.com",
    ];
    let host = url.host_str().unwrap_or("");
    let path = url.path().to_ascii_lowercase();
    url.as_str() == "about:blank"
        || features.size().is_some()
        || SIGN_IN.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
        || path.contains("/oauth") || path.contains("/authorize")
}

static POPUPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// A small window of its own that shares cookies and sign-ins with the tabs.
// The page can talk to it and close it, as in Edge or Chrome.
fn popup_window(app: &AppHandle, url: &url::Url, features: tauri::webview::NewWindowFeatures) -> Option<tauri::WebviewWindow> {
    let n = POPUPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sized = features.size().is_some();
    let blank: url::Url = "about:blank".parse().ok()?;
    let mut b = tauri::WebviewWindowBuilder::new(app, format!("popup-{n}"), WebviewUrl::External(blank))
        .title(url.host_str().unwrap_or("Sign in"))
        .window_features(features)
        .on_document_title_changed(|w, title| {
            let _ = w.set_title(&title);
        });
    if !sized {
        b = b.inner_size(520.0, 680.0).center();
    }
    // Sign-in pop-ups (e.g. "Sign in with Google") also save and fill logins through Gateway.
    b = b.initialization_script(LOGIN_JS);
    let w = b.build().ok()?;
    hook_logins(app, w.as_ref());
    Some(w)
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[tauri::command]
fn show_tab(app: AppHandle, label: String) {
    let prev = app.state::<Mutex<Ui>>().lock().unwrap().active.replace(label.clone());
    if let Some(p) = prev.and_then(|p| app.get_webview(&p)) {
        tune_webview(&p, false, false);
    }
    if let Some(w) = app.get_webview(&label) {
        tune_webview(&w, true, false);
    }
    layout(&app);
}

// Tabs that are playing sound right now (a video or music), so they are never put to sleep.
#[tauri::command]
async fn tabs_playing_audio(app: AppHandle) -> Vec<String> {
    #[cfg(windows)]
    {
        let mut waiting = Vec::new();
        for (label, wv) in app.webviews() {
            if !is_tab(&label) {
                continue;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = wv.with_webview(move |pw| unsafe {
                use webview2_com::Microsoft::Web::WebView2::Win32::*;
                use windows::core::Interface;
                let mut playing = windows::core::BOOL(0);
                if let Ok(core) = pw.controller().CoreWebView2() {
                    if let Ok(c8) = core.cast::<ICoreWebView2_8>() {
                        let _ = c8.IsDocumentPlayingAudio(&mut playing);
                    }
                }
                let _ = tx.send(playing.as_bool());
            });
            waiting.push((label, rx));
        }
        waiting
            .into_iter()
            .filter_map(|(l, rx)| matches!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(true)).then_some(l))
            .collect()
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Vec::new()
    }
}

#[tauri::command]
fn close_tab(app: AppHandle, label: String) {
    if let Some(w) = app.get_webview(&label) {
        let _ = w.close();
    }
    let ui = app.state::<Mutex<Ui>>();
    let mut ui = ui.lock().unwrap();
    if ui.active.as_deref() == Some(label.as_str()) {
        ui.active = None;
    }
}

#[tauri::command]
fn go(app: AppHandle, label: String, url: String) -> Result<(), String> {
    let w = app.get_webview(&label).ok_or("tab not open")?;
    w.navigate(url.parse().map_err(|e: url::ParseError| e.to_string())?).map_err(|e| e.to_string())
}

#[tauri::command]
fn nav(app: AppHandle, label: String, action: String) {
    if let Some(w) = app.get_webview(&label) {
        let _ = match action.as_str() {
            "back" => w.eval("history.back()"),
            "forward" => w.eval("history.forward()"),
            _ => w.reload(),
        };
    }
}

#[tauri::command]
fn set_zoom(app: AppHandle, label: String, zoom: f64) {
    if let Some(w) = app.get_webview(&label) {
        let _ = w.set_zoom(zoom.clamp(0.25, 5.0));
    }
}

#[tauri::command]
fn set_panel(app: AppHandle, open: bool) {
    app.state::<Mutex<Ui>>().lock().unwrap().panel_open = open;
    layout(&app);
}

#[tauri::command]
fn load_state(app: AppHandle) -> String {
    fs::read_to_string(cfg_path(&app, "state.json")).unwrap_or_else(|_| "{}".into())
}

#[tauri::command]
fn save_state(app: AppHandle, json: String) -> Result<(), String> {
    let p = cfg_path(&app, "state.json");
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, json).and_then(|_| fs::rename(&tmp, &p)).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_settings(app: AppHandle) -> Settings {
    app.state::<Mutex<Ui>>().lock().unwrap().settings.clone()
}

// Returns true when the change needs a restart to take effect.
#[tauri::command]
fn set_settings(app: AppHandle, settings: Settings) -> Result<bool, String> {
    let ui = app.state::<Mutex<Ui>>();
    let mut ui = ui.lock().unwrap();
    let restart = browser_args(&settings) != ui.args || settings.tnr != ui.settings.tnr;
    let theme_changed = settings.theme != ui.settings.theme;
    let pick_changed = settings.pick_db != ui.settings.pick_db;
    ui.settings = settings.clone();
    drop(ui);
    if pick_changed {
        for (label, wv) in app.webviews() {
            if label.starts_with("tab-") {
                intercept_chooser(&wv, settings.pick_db);
            }
        }
    }
    if theme_changed {
        apply_theme(&app, &settings.theme);
    }
    fs::write(cfg_path(&app, "settings.json"), serde_json::to_string_pretty(&settings).unwrap())
        .map_err(|e| e.to_string())?;
    Ok(restart)
}

#[tauri::command]
fn restart(app: AppHandle) {
    app.restart();
}

#[tauri::command]
async fn pick_book(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    app.dialog()
        .file()
        .add_filter("Books", &["epub", "pdf"])
        .blocking_pick_file()
        .and_then(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
fn file_url(path: String) -> Result<String, String> {
    url::Url::from_file_path(&path).map(|u| u.to_string()).map_err(|_| "bad path".into())
}

#[derive(Serialize)]
struct Bookmark {
    title: String,
    url: String,
    folder: String,
}

fn walk_chrome(node: &serde_json::Value, folder: &str, out: &mut Vec<Bookmark>) {
    match node.get("type").and_then(|t| t.as_str()) {
        Some("url") => {
            if let Some(url) = node.get("url").and_then(|u| u.as_str()) {
                if url.starts_with("http") {
                    out.push(Bookmark {
                        title: node.get("name").and_then(|n| n.as_str()).unwrap_or(url).to_string(),
                        url: url.to_string(),
                        folder: folder.to_string(),
                    });
                }
            }
        }
        Some("folder") => {
            let name = node.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let top = ["Bookmarks bar", "Bookmarks", "Other bookmarks", "Mobile bookmarks"].contains(&name);
            let sub = if top { folder.to_string() } else if folder.is_empty() { name.to_string() } else { format!("{folder} / {name}") };
            if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
                for c in children {
                    walk_chrome(c, &sub, out);
                }
            }
        }
        _ => {}
    }
}

// Reads Chrome's own bookmark file for every Chrome profile on this computer.
// Chrome does not need to be closed: the file is plain JSON and is only read.
#[tauri::command]
fn chrome_bookmarks() -> Result<Vec<Bookmark>, String> {
    let base = std::env::var("LOCALAPPDATA").map_err(|_| "Chrome not found")?;
    let root = PathBuf::from(base).join("Google").join("Chrome").join("User Data");
    let mut out = Vec::new();
    let entries = fs::read_dir(&root).map_err(|_| "Chrome is not installed for this Windows account")?;
    for e in entries.flatten() {
        let f = e.path().join("Bookmarks");
        let Ok(text) = fs::read_to_string(&f) else { continue };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        if let Some(roots) = json.get("roots").and_then(|r| r.as_object()) {
            for (_, r) in roots {
                walk_chrome(r, "", &mut out);
            }
        }
    }
    if out.is_empty() {
        return Err("No Chrome bookmarks were found".into());
    }
    Ok(out)
}

// Fallback: a bookmarks file exported from any browser (Netscape HTML format).
#[tauri::command]
async fn pick_bookmarks_file(app: AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let Some(p) = app.dialog().file().add_filter("Bookmarks file", &["html", "htm"]).blocking_pick_file() else {
        return Ok(None);
    };
    let path = p.into_path().map_err(|e| e.to_string())?;
    fs::read_to_string(path).map(Some).map_err(|e| e.to_string())
}

// ---- Bookmarks Merger, built in.
// Browser starts the Merger's background service itself (hidden, no console window),
// shows its dashboard as a tab and takes part in the sync as "Browser".
// The service keeps running after Browser closes, so Chrome, Edge and Brave stay in sync.
const MERGER: &str = "127.0.0.1:47615";

// Done here rather than in the page because WebView2 blocks pages from calling local addresses.
fn merger_http(path: &str, origin: &str, body: &str) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr: SocketAddr = MERGER.parse().unwrap();
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|_| "offline".to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(20))).ok();
    s.set_write_timeout(Some(Duration::from_secs(20))).ok();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {MERGER}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(req.as_bytes()).and_then(|_| s.write_all(body.as_bytes())).map_err(|e| e.to_string())?;
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&resp);
    let (head, rest) = text.split_once("\r\n\r\n").ok_or("bad reply")?;
    let code = head.split_whitespace().nth(1).unwrap_or("0");
    if code != "200" {
        return Err(format!("service answered {code}"));
    }
    Ok(rest.to_string())
}

// Browser's built-in connector (the Merger's own sync code, running in the browser bar).
#[tauri::command]
async fn merger_post(body: String) -> Result<String, String> {
    merger_http("/api/sync", "http://tauri.localhost", &body)
}

// The "Allow" click for Browser, made from the Settings panel instead of the dashboard.
// Only this one dashboard action is reachable from Browser's own screens; web pages cannot call it.
#[tauri::command]
async fn merger_allow() -> Result<String, String> {
    merger_http("/api/approve_connector", "http://127.0.0.1:47615", r#"{"browser":"Browser"}"#)
}

fn merger_running() -> bool {
    use std::net::{SocketAddr, TcpStream};
    let addr: SocketAddr = MERGER.parse().unwrap();
    TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(400)).is_ok()
}

fn is_merger_dir(p: &std::path::Path) -> bool {
    p.join("bookmarks_merger.py").is_file() && p.join("bm_service.py").is_file()
}

// The folder the user chose, else the usual places.
fn merger_dir(s: &Settings) -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = Vec::new();
    if !s.merger_dir.is_empty() {
        c.push(PathBuf::from(&s.merger_dir));
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        for sub in [r"Documents\Bookmarks Merger", r"Desktop\Bookmarks Merger", "Bookmarks Merger"] {
            c.push(PathBuf::from(&home).join(sub));
        }
    }
    c.into_iter().find(|p| is_merger_dir(p))
}

// pythonw.exe runs Python without a console window. The Microsoft Store shortcut
// (WindowsApps) is tried last because on some PCs it only opens the Store.
fn find_pythonw() -> Option<PathBuf> {
    let env = |k: &str| std::env::var(k).ok().map(PathBuf::from);
    let mut c: Vec<PathBuf> = Vec::new();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for d in dirs.iter().filter(|d| !d.to_string_lossy().contains("WindowsApps")) {
        c.push(d.join("pythonw.exe"));
    }
    let mut versions = |root: Option<PathBuf>| {
        if let Some(Ok(rd)) = root.map(fs::read_dir) {
            let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| {
                p.file_name().map(|n| n.to_string_lossy().to_lowercase().starts_with("python")).unwrap_or(false)
            }).collect();
            v.sort();
            v.reverse(); // newest first
            c.extend(v.into_iter().map(|p| p.join("pythonw.exe")));
        }
    };
    versions(env("LOCALAPPDATA").map(|p| p.join("Programs").join("Python")));
    versions(env("ProgramFiles"));
    if let Some(home) = env("USERPROFILE") {
        c.push(home.join("anaconda3").join("pythonw.exe"));
        c.push(home.join("miniconda3").join("pythonw.exe"));
    }
    if let Some(p) = env("LOCALAPPDATA") {
        c.push(p.join("Programs").join("Python").join("Launcher").join("pyw.exe"));
    }
    if let Some(p) = env("SystemRoot") {
        c.push(p.join("pyw.exe"));
    }
    for d in dirs.iter().filter(|d| d.to_string_lossy().contains("WindowsApps")) {
        c.push(d.join("pythonw.exe"));
    }
    c.into_iter().find(|p| p.is_file())
}

#[derive(Serialize)]
struct MergerStart {
    status: String, // "running", "nofolder", "nopython" or "failed"
    dir: String,
}

// Starts the Bookmarks Merger service if it is not already running, without a console window.
#[tauri::command]
async fn merger_start(app: AppHandle) -> MergerStart {
    let settings = app.state::<Mutex<Ui>>().lock().unwrap().settings.clone();
    let dir = merger_dir(&settings);
    let shown = dir.as_ref().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let out = |status: &str| MergerStart { status: status.into(), dir: shown.clone() };
    if merger_running() {
        return out("running");
    }
    let Some(dir) = dir else { return out("nofolder") };
    let Some(py) = find_pythonw() else { return out("nopython") };
    let mut cmd = std::process::Command::new(py);
    cmd.arg(dir.join("bookmarks_merger.py")).arg("serve").current_dir(&dir)
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // no window | detached | own process group: it outlives Browser
        cmd.creation_flags(0x0800_0000 | 0x0000_0008 | 0x0000_0200);
    }
    if cmd.spawn().is_err() {
        return out("failed");
    }
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if merger_running() {
            return out("running");
        }
    }
    out("failed")
}

// "Change folder": pick the Bookmarks Merger folder by hand.
#[tauri::command]
async fn merger_pick_dir(app: AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let Some(p) = app.dialog().file().set_title("Choose the Bookmarks Merger folder").blocking_pick_folder() else {
        return Ok(None);
    };
    let path = p.into_path().map_err(|e| e.to_string())?;
    if !is_merger_dir(&path) {
        return Err("That folder does not contain Bookmarks Merger (bookmarks_merger.py).".into());
    }
    let shown = path.to_string_lossy().into_owned();
    let settings = {
        let ui = app.state::<Mutex<Ui>>();
        let mut ui = ui.lock().unwrap();
        ui.settings.merger_dir = shown.clone();
        ui.settings.clone()
    };
    fs::write(cfg_path(&app, "settings.json"), serde_json::to_string_pretty(&settings).unwrap()).map_err(|e| e.to_string())?;
    Ok(Some(shown))
}

#[tauri::command]
fn read_book(path: String) -> Result<tauri::ipc::Response, String> {
    if !path.to_lowercase().ends_with(".epub") {
        return Err("Only EPUB files are read here".into());
    }
    fs::read(&path).map(tauri::ipc::Response::new).map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        // Opening a file or the shortcut again goes to the window that is already open.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if let Some(p) = doc_arg(&argv) {
                let _ = app.emit_to("chrome", "open-file", p);
            }
            if let Some(w) = app.get_window("main") {
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            open_tab, show_tab, close_tab, go, nav, set_zoom, set_panel, load_state, save_state,
            get_settings, set_settings, restart, pick_book, file_url, read_book,
            chrome_bookmarks, pick_bookmarks_file, merger_post, merger_allow, merger_start, merger_pick_dir, launch_file, make_default, is_default,
            cancel_download, cancel_upload, open_download, open_downloads_folder, tabs_playing_audio, login_undo, glass_state, win_ctl, win_maxed, win_active_now
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let settings = load_settings(&handle);
            let args = browser_args(&settings);
            // Gateway (the vault app) holds website logins; see hook_logins.
            app.manage(gateway_client::Gateway::new("Browser"));
            app.manage(Mutex::new(Ui { panel_open: false, active: None, settings, glass: false, args: args.clone(), launch: doc_arg(&std::env::args().collect::<Vec<_>>()) }));
            let win = WindowBuilder::new(app, "main")
                .title("Browser")
                .inner_size(1280.0, 820.0)
                .min_inner_size(520.0, 400.0)
                .maximized(true)
                .decorations(false)
                .shadow(true)
                // See-through, so Windows can blur what is behind the bars when the glass look is on.
                // With glass off the bars paint themselves solid and nothing shows through.
                .transparent(true)
                .build()?;
            let size = win.inner_size()?.to_logical::<f64>(win.scale_factor()?);
            win.add_child(
                WebviewBuilder::new("chrome", WebviewUrl::App("index.html".into()))
                    .additional_browser_args(&args)
                    .transparent(true)
                    .disable_drag_drop_handler(),
                LogicalPosition::new(0.0, 0.0),
                size,
            )?;
            let theme = app.state::<Mutex<Ui>>().lock().unwrap().settings.theme.clone();
            apply_theme(&handle, &theme);
            refresh_glass(&handle, true);
            // Testing only: BROWSER_TEST_EXIT=<seconds> closes the app by itself, so a test never has to end a process.
            if let Some(secs) = std::env::var("BROWSER_TEST_EXIT").ok().and_then(|v| v.parse::<u64>().ok()) {
                let h3 = handle.clone();
                std::thread::spawn(move || { std::thread::sleep(std::time::Duration::from_secs(secs.clamp(1, 600))); h3.exit(0); });
            }
            let h2 = handle.clone();
            win.on_window_event(move |e| {
                if let WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } = e {
                    layout(&h2);
                    let _ = h2.emit_to("chrome", "maxed", h2.get_window("main").and_then(|w| w.is_maximized().ok()).unwrap_or(false));
                }
                if let WindowEvent::Focused(f) = e {
                    if *f { refresh_glass(&h2, false); }
                    // the window buttons go soft grey while another program is in front (style guide 10)
                    let h4 = h2.clone();
                    std::thread::spawn(move || { std::thread::sleep(std::time::Duration::from_millis(60)); let _ = h4.emit_to("chrome", "active", win_active(&h4)); });
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Browser failed to start");
}
