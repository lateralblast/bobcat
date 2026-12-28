// bobcat: the iDRAC HTML5 virtual console in its own window
// Version: 1.1.9
// License: CC BY-NC-SA 4.0 (see LICENSE.md)
//
// The iDRAC's HTML5 console is a web page (virtualconsolehtml5.html) that needs a logged-in web
// session. We log in ourselves over a TLS connection whose certificate is checked against the
// pinned one *before* the password is sent, read the few session values the page needs, give the
// session cookie to a new web view window and open the page there. The same pin is enforced for
// the window's own connections, and closing the window (or the app) logs the session out.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

#[cfg(not(target_os = "ios"))]
use tauri::webview::cookie::Cookie;
#[cfg(not(target_os = "ios"))]
use tauri::webview::{NewWindowFeatures, NewWindowResponse, WebviewBuilder};
#[cfg(not(target_os = "ios"))]
use tauri::{LogicalPosition, LogicalSize, Url, WebviewUrl, WebviewWindowBuilder};
use tauri::AppHandle;
#[cfg(not(target_os = "ios"))]
use tauri::Manager;

pub(crate) const LABEL: &str = "html5console";

use crate::ilo::{self, Vendor};

/// A logged-in iDRAC web session we must log out of.
#[derive(Clone)]
pub(crate) struct WebSession {
    pub(crate) ip: String,
    pub(crate) cookie: String, // "-http-session-=..."
    pub(crate) st2: String,
    pub(crate) vendor: Vendor,
}

pub(crate) static SESSIONS: Mutex<Vec<WebSession>> = Mutex::new(Vec::new());

/// The certificate each iDRAC presented on its last connection, kept only after it passed the pin
/// check (PEM). The Java viewer's trust store is filled from it.
static PEERS: Mutex<Vec<(String, Vec<u8>)>> = Mutex::new(Vec::new());

pub(crate) fn pinned_peer_pem(ip: &str) -> Option<Vec<u8>> {
    PEERS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(i, _)| i == ip).map(|(_, p)| p.clone())
}

pub(crate) struct Resp {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Resp {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn decode_chunked(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(nl) = b.windows(2).position(|w| w == b"\r\n") else { break };
        let size = usize::from_str_radix(std::str::from_utf8(&b[..nl]).unwrap_or("0").split(';').next().unwrap_or("0").trim(), 16).unwrap_or(0);
        b = &b[nl + 2..];
        if size == 0 || b.len() < size {
            out.extend_from_slice(&b[..b.len().min(size)]);
            break;
        }
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
    out
}

/// One HTTPS request on a fresh TLS connection. The certificate is checked against the
/// pin (saved on first use) before anything is written, so credentials never reach an
/// impostor.
/// A TLS connection to the BMC's web server on port 443. The certificate is checked against the pin
/// (saved on first use) before the caller writes anything, and remembered for the web view.
pub(crate) fn tls_connect(ip: &str) -> Result<openssl::ssl::SslStream<TcpStream>, String> {
    use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode};
    let addr = (ip, 443).to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| format!("connect failed: {e}"))?;
    tcp.set_read_timeout(Some(Duration::from_secs(60))).ok();
    tcp.set_write_timeout(Some(Duration::from_secs(20))).ok();
    let mut b = SslConnector::builder(SslMethod::tls()).map_err(|e| e.to_string())?;
    b.set_verify(SslVerifyMode::NONE);
    b.set_cipher_list("ALL:@SECLEVEL=0").map_err(|e| e.to_string())?;
    let mut cfg = b.build().configure().map_err(|e| e.to_string())?;
    cfg.set_verify_hostname(false);
    cfg.set_use_server_name_indication(false);
    let tls = cfg.connect(ip, tcp).map_err(|e| format!("tls handshake: {e}"))?;
    crate::check_pin(ip, &tls)?;
    if let Some(pem) = tls.ssl().peer_certificate().and_then(|c| c.to_pem().ok()) {
        let mut peers = PEERS.lock().unwrap_or_else(|e| e.into_inner());
        peers.retain(|(i, _)| i != ip);
        peers.push((ip.to_string(), pem));
    }
    Ok(tls)
}

pub(crate) fn request(ip: &str, method: &str, path: &str, extra: &[(&str, String)], body: Option<&str>) -> Result<Resp, String> {
    let mut tls = tls_connect(ip)?;

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {ip}\r\nConnection: close\r\nAccept-Encoding: gzip\r\nUser-Agent: bobcat\r\n"
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(body) = body {
        if !extra.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            req.push_str("Content-Type: application/x-www-form-urlencoded\r\n");
        }
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    if let Some(body) = body {
        req.push_str(body);
    }
    tls.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let mut read_error = None;
    loop {
        match tls.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            // the server may close without a TLS goodbye; whether that cut the answer short is
            // checked below against Content-Length / the gzip stream
            Err(_) if !raw.is_empty() => {
                read_error = Some("connection ended without a TLS close".to_string());
                break;
            }
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("malformed HTTP response")?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.lines();
    let status: u16 = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).ok_or("bad status line")?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect();
    let mut body = raw[split + 4..].to_vec();
    let truncated = |what: &str| format!("{what} (the iDRAC cut the answer short: {})", read_error.as_deref().unwrap_or("connection closed early"));
    if headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked")) {
        body = decode_chunked(&body);
    } else if let Some(len) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
    {
        if body.len() < len {
            return Err(truncated(&format!("{method} {path}: got {} of {len} bytes", body.len())));
        }
    }
    // the iDRAC serves its static files only to clients that accept gzip
    if headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-encoding") && v.contains("gzip")) {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(&body[..]).read_to_end(&mut plain).map_err(|e| {
            if read_error.is_some() { truncated(&format!("{method} {path}: bad gzip body: {e}")) } else { format!("bad gzip body: {e}") }
        })?;
        body = plain;
    }
    Ok(Resp { status, headers, body })
}

fn tag(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{name}>"))? + start;
    Some(xml[start..end].trim().to_string())
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// What the console page needs, taken from a fresh login.
pub(crate) struct Console {
    pub(crate) session: WebSession,
    pub(crate) url: String,
    /// the iDRAC's language strings: the viewer page reads them from window.opener.top.localeObj
    pub(crate) locale: String,
    pub(crate) vendor: Vendor,
    /// the host the web view uses (the BMC's address, or 127.0.0.1 when a local relay is in between): the cookie's domain
    pub(crate) web_host: String,
    /// the first session token (ST1), which the Java viewer's launch file is requested with
    pub(crate) st1: String,
}

fn login(ip: &str, user: &str, pass: &str) -> Result<Console, String> {
    login_as(ip, user, pass, "2")
}

/// Log in and check that the iDRAC's virtual console plugin is `plugin` ("2" = HTML5, "1" = Java).
pub(crate) fn login_as(ip: &str, user: &str, pass: &str, plugin: &str) -> Result<Console, String> {
    let body = format!("user={}&password={}", pct(user), pct(pass));
    let r = request(ip, "POST", "/data/login", &[], Some(&body))?;
    if r.status != 200 {
        return Err(format!("login failed: HTTP {}", r.status));
    }
    let xml = r.text();
    let auth: i32 = tag(&xml, "authResult").and_then(|v| v.parse().ok()).unwrap_or(99);
    if auth != 0 {
        return Err(match auth {
            1 => "login failed: wrong user name or password".into(),
            2 => "login failed: no user name given".into(),
            3 => "login failed: no password given".into(),
            4 => "login failed: this user is not allowed to log in".into(),
            5 => "login failed: the iDRAC has no free web sessions (close one and try again)".into(),
            _ => format!("login failed (code {auth})"),
        });
    }
    let forward = tag(&xml, "forwardUrl").ok_or("login response had no forwardUrl")?;
    let st1 = forward.split("ST1=").nth(1).and_then(|s| s.split(',').next()).ok_or("no ST1 token")?.to_string();
    let st2 = forward.split("ST2=").nth(1).ok_or("no ST2 token")?.trim().to_string();
    let cookie = r
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, v)| v.split(';').next().filter(|c| c.starts_with("-http-session-=")).map(|c| c.to_string()))
        .ok_or("login gave no session cookie")?;
    let session = WebSession { ip: ip.to_string(), cookie, st2: st2.clone(), vendor: Vendor::Dell };
    // from here on the session exists on the iDRAC: always log out if we give up
    SESSIONS.lock().unwrap().push(session.clone());
    let get = |path: &str| -> Result<serde_json::Value, String> {
        let r = request(ip, "GET", path, &[("Cookie", session.cookie.clone()), ("ST2", st2.clone())], None)?;
        serde_json::from_str(&r.text()).map_err(|_| format!("unexpected answer from {path} (HTTP {})", r.status))
    };
    let ssn = get("/session?getSsnVar=aimSession,accessConsoleRedirection,accessVirtualMedia")?;
    let props = get("/session?aimGetIntProp=rp_int_apcp_port,gui_kvm_plugin_type,vkvm_bool_enabled")?;
    let pick = |v: &serde_json::Value, group: &str, key: &str| -> String {
        match &v[group][key] {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    };
    if pick(&ssn, "getSsnVar", "accessConsoleRedirection") != "1" {
        return Err("this user may not use the virtual console".into());
    }
    if pick(&props, "aimGetIntProp", "vkvm_bool_enabled") != "1" {
        return Err("the virtual console is disabled on the iDRAC (bobcat-cli --enable html5)".into());
    }
    if pick(&props, "aimGetIntProp", "gui_kvm_plugin_type") != plugin {
        return Err(if plugin == "1" {
            "the iDRAC console plugin is not Java (bobcat-cli --enable java selects it)".into()
        } else {
            "the iDRAC console plugin is not HTML5 (bobcat-cli --enable html5 selects it)".into()
        });
    }
    // only the HTML5 viewer page reads the language file
    let locale_obj = if plugin == "2" {
        let locale = request(ip, "GET", "/locale/locale_en.json", &[("Cookie", session.cookie.clone()), ("ST2", st2.clone())], None)?;
        // the file is {"localeString": {...}}; the web interface uses the inner object as localeObj
        serde_json::from_slice::<serde_json::Value>(&locale.body)
            .ok()
            .and_then(|v| v.get("localeString").cloned())
            .filter(|v| v.is_object())
            .ok_or_else(|| format!("could not read the iDRAC language file (HTTP {})", locale.status))?
    } else {
        serde_json::Value::Null
    };
    let aim = pick(&ssn, "getSsnVar", "aimSession");
    let port = pick(&props, "aimGetIntProp", "rp_int_apcp_port");
    // the viewer shows its Virtual Media button when vmPriv is true (the web UI sends true when the
    // user has the virtual media privilege); BOBCAT_HTML5_VM=0 hides it again
    let vm_priv = pick(&ssn, "getSsnVar", "accessVirtualMedia") == "1" && std::env::var("BOBCAT_HTML5_VM").map_or(true, |v| v != "0");
    if debug_on() {
        eprintln!("[bobcat] html5: virtual media privilege: {vm_priv}");
    }
    let url = format!(
        "https://{ip}/virtualconsolehtml5.html?ipAddr={ip}&kvmPort={port}&vmPriv={vm_priv}&lang=en&aimSession={aim}&ST2={st2}&TokenName=ST1&TokenKey={st1}"
    );
    Ok(Console { session, url, locale: locale_obj.to_string(), st1, vendor: Vendor::Dell, web_host: ip.to_string() })
}

fn logout(s: &WebSession) {
    if s.vendor == Vendor::Hpe {
        ilo::logout(s);
        SESSIONS.lock().unwrap().retain(|x| x.cookie != s.cookie);
        return;
    }
    let _ = request(&s.ip, "GET", "/data/logout", &[("Cookie", s.cookie.clone()), ("ST2", s.st2.clone())], None);
    SESSIONS.lock().unwrap().retain(|x| x.cookie != s.cookie);
}

/// Log every open web session out (window close, Ctrl+C, SIGTERM).
pub fn logout_all() {
    let all: Vec<WebSession> = SESSIONS.lock().unwrap().clone();
    let handles: Vec<_> = all.into_iter().map(|s| std::thread::spawn(move || logout(&s))).collect();
    for h in handles {
        let _ = h.join();
    }
}

/// Make the web view accept the iDRAC's self-signed certificate, but only if it is exactly
/// the pinned one (the connection was already checked once in `request`).
#[cfg(target_os = "linux")]
fn pin_webview_tls(webview: &tauri::Webview) {
    use webkit2gtk::gio::prelude::*;
    use webkit2gtk::{SettingsExt, WebContextExt, WebViewExt};
    let _ = webview.with_webview(|pw| {
        let wv = pw.inner();
        // WebKit blocks window.open() that is not the result of a click, before the app is
        // even asked; the viewer opens its certificate window automatically when it loads
        if let Some(settings) = WebViewExt::settings(&wv) {
            settings.set_javascript_can_open_windows_automatically(true);
        }
        wv.connect_load_failed_with_tls_errors(|wv, uri, cert, _errors| {
            let host = uri.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("").to_string();
            let Some(der) = cert.certificate() else { return false };
            let Ok(hash) = openssl::hash::hash(openssl::hash::MessageDigest::sha256(), &der) else { return false };
            let fp = hash.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
            if crate::load_pins().get(&host) == Some(&fp) {
                if let Some(ctx) = wv.context() {
                    ctx.allow_tls_certificate_for_host(cert, &host);
                }
                wv.load_uri(uri);
                true
            } else {
                eprintln!("[bobcat] blocked a certificate for {host} that does not match the pinned one ({fp})");
                false
            }
        });
    });
}

/// macOS: WKWebView refuses a self-signed certificate unless the navigation delegate answers the
/// server-trust challenge, and wry's delegate does not. Add that method to the delegate's class
/// (once; every web view shares the class): accept the certificate only if its SHA-256 is exactly
/// the pinned one for that host, otherwise cancel.
#[cfg(target_os = "macos")]
fn pin_webview_tls(webview: &tauri::Webview) {
    use objc2::ffi::class_addMethod;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{msg_send, sel};
    static ADDED: std::sync::Once = std::sync::Once::new();
    static FAILED: std::sync::Once = std::sync::Once::new();
    let _ = webview.with_webview(|pw| unsafe {
        let wk = pw.inner() as *mut AnyObject;
        // the viewer opens its certificate window automatically when it loads
        let config: *mut AnyObject = msg_send![wk, configuration];
        let prefs: *mut AnyObject = msg_send![config, preferences];
        let _: () = msg_send![prefs, setJavaScriptCanOpenWindowsAutomatically: true];
        let delegate: *mut AnyObject = msg_send![wk, navigationDelegate];
        if debug_on() {
            eprintln!("[bobcat] macOS web view delegate: {delegate:?}");
        }
        if delegate.is_null() {
            return;
        }
        let class = (*delegate).class() as *const AnyClass as *mut _;
        ADDED.call_once(|| {
            let imp: unsafe extern "C-unwind" fn() = std::mem::transmute(mac_tls::challenge as mac_tls::Challenge);
            let ok = class_addMethod(
                class,
                sel!(webView:didReceiveAuthenticationChallenge:completionHandler:),
                imp,
                c"v@:@@@?".as_ptr(),
            );
            if !ok.as_bool() {
                eprintln!("[bobcat] could not add the certificate check to the web view");
            }
        });
        // log why a navigation fails (wry does not): the error's domain, code and description
        FAILED.call_once(|| {
            // also say when a navigation starts or is redirected (same signature, the third argument is the navigation)
            for sel in [sel!(webView:didStartProvisionalNavigation:), sel!(webView:didReceiveServerRedirectForProvisionalNavigation:)] {
                let imp: unsafe extern "C-unwind" fn() = std::mem::transmute(mac_tls::started as mac_tls::Started);
                if !class_addMethod(class, sel, imp, c"v@:@@".as_ptr()).as_bool() && debug_on() {
                    eprintln!("[bobcat] the web view already handles {sel:?}");
                }
            }
            for sel in [sel!(webView:didFailProvisionalNavigation:withError:), sel!(webView:didFailNavigation:withError:)] {
                let imp: unsafe extern "C-unwind" fn() = std::mem::transmute(mac_tls::failed as mac_tls::Failed);
                if !class_addMethod(class, sel, imp, c"v@:@@@".as_ptr()).as_bool() && debug_on() {
                    eprintln!("[bobcat] the web view already handles {sel:?}");
                }
            }
        });
        // WebKit caches which delegate methods exist when the delegate is set, so set it again
        // (every web view needs this) or the method added above is never called
        let _: () = msg_send![wk, setNavigationDelegate: delegate];
    });
}

// (iOS: the console view's own delegate in html5_ios.rs uses it too)
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) mod mac_tls {
    use objc2::encode::{Encode, Encoding};
    use objc2::runtime::{AnyClass, AnyObject, Sel};
    use objc2::msg_send;
    use std::ffi::{c_void, CStr};

    #[repr(transparent)]
    #[derive(Clone, Copy)]
    struct SecTrustPtr(*mut c_void);
    unsafe impl Encode for SecTrustPtr {
        const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("__SecTrust", &[]));
    }

    pub type Challenge = extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, &block2::Block<dyn Fn(isize, *mut AnyObject)>);

    unsafe fn text(s: *mut AnyObject) -> String {
        if s.is_null() {
            return String::new();
        }
        let p: *const std::ffi::c_char = unsafe { msg_send![s, UTF8String] };
        if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
    }

    pub type Started = extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);

    pub extern "C" fn started(_this: *mut AnyObject, cmd: Sel, webview: *mut AnyObject, _navigation: *mut AnyObject) {
        unsafe {
            let url: *mut AnyObject = msg_send![webview, URL];
            let url = if url.is_null() { String::new() } else { text(msg_send![url, absoluteString]) };
            // the query may hold a session key
            let url = url.split('?').next().unwrap_or("").to_string();
            eprintln!("[bobcat] {}: {url}", if cmd.name().to_bytes().contains(&b'R') { "navigation redirected" } else { "navigation started" });
        }
    }

    pub type Failed = extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject);

    /// webView:didFailProvisionalNavigation:withError: (and didFailNavigation): say what went wrong.
    pub extern "C" fn failed(_this: *mut AnyObject, _cmd: Sel, _webview: *mut AnyObject, _navigation: *mut AnyObject, error: *mut AnyObject) {
        unsafe {
            let domain = text(msg_send![error, domain]);
            let code: isize = msg_send![error, code];
            let desc = text(msg_send![error, localizedDescription]);
            let info: *mut AnyObject = msg_send![error, userInfo];
            let url = if info.is_null() {
                String::new()
            } else {
                let key: *mut AnyObject = msg_send![objc2::class!(NSString), stringWithUTF8String: c"NSErrorFailingURLStringKey".as_ptr()];
                let v: *mut AnyObject = msg_send![info, objectForKey: key];
                text(v)
            };
            eprintln!("[bobcat] navigation failed: {domain} {code}: {desc} {}", url.split('?').next().unwrap_or("")); // (no query: it may hold a session key)
        }
    }

    // NSURLSessionAuthChallengeDisposition: 0 use credential, 1 default handling, 2 cancel
    pub extern "C" fn challenge(
        _this: *mut AnyObject,
        _cmd: Sel,
        _webview: *mut AnyObject,
        challenge: *mut AnyObject,
        completion: &block2::Block<dyn Fn(isize, *mut AnyObject)>,
    ) {
        use core_foundation::base::TCFType;
        use security_framework::trust::SecTrust;
        unsafe {
            let space: *mut AnyObject = msg_send![challenge, protectionSpace];
            let method = text(msg_send![space, authenticationMethod]);
            let host = text(msg_send![space, host]);
            if super::debug_on() {
                eprintln!("[bobcat] challenge: {method} for {host}");
            }
            let trust: SecTrustPtr = msg_send![space, serverTrust];
            if method != "NSURLAuthenticationMethodServerTrust" || trust.0.is_null() {
                return completion.call((1, std::ptr::null_mut()));
            }
            let st = SecTrust::wrap_under_get_rule(trust.0 as _);
            let fp = st.certificate_at_index(0).and_then(|c| {
                let h = openssl::hash::hash(openssl::hash::MessageDigest::sha256(), &c.to_der()).ok()?;
                Some(h.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
            });
            if fp.is_some() && (crate::load_pins().get(&host) == fp.as_ref() || crate::ilo_relay::is_ours(fp.as_ref())) {
                let class = AnyClass::get(c"NSURLCredential").unwrap();
                let cred: *mut AnyObject = msg_send![class, credentialForTrust: trust];
                completion.call((0, cred));
            } else {
                eprintln!("[bobcat] blocked a certificate for {host} that does not match the pinned one ({})", fp.unwrap_or_default());
                completion.call((2, std::ptr::null_mut()));
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios")))]
fn pin_webview_tls(_webview: &tauri::Webview) {}

/// The iDRAC ends idle web sessions; the viewer page does not keep this one alive without
/// its original opener window, so ping the session every couple of minutes while it exists.
pub(crate) fn keep_alive(s: WebSession) {
    std::thread::spawn(move || loop {
        for _ in 0..(if s.vendor == Vendor::Hpe { 60 } else { 120 }) {
            std::thread::sleep(Duration::from_secs(1));
            if !SESSIONS.lock().unwrap().iter().any(|x| x.cookie == s.cookie) {
                return;
            }
        }
        if s.vendor == Vendor::Hpe {
            ilo::ping(&s);
        } else {
            let _ = request(&s.ip, "GET", "/session?getSsnVar=aimSession", &[("Cookie", s.cookie.clone()), ("ST2", s.st2.clone())], None);
        }
    });
}

static CLOSING: AtomicBool = AtomicBool::new(false);
/// Height (CSS px) the main page needs for its toolbar and status bar; reported by the front end.
static TOP_HEIGHT: AtomicI32 = AtomicI32::new(0);
/// Height of the toolbar alone (the rest of TOP_HEIGHT is the status bar, at the bottom of the page).
/// Only macOS uses it: there the console view sits between the toolbar and the status bar.
static BAR_HEIGHT: AtomicI32 = AtomicI32::new(0);

/// iOS: how far up from the bottom of the main page the console view may reach (the on-screen keyboard panel is there).
static RESERVE: AtomicI32 = AtomicI32::new(0);

pub(crate) fn debug_on() -> bool {
    std::env::var("BOBCAT_DEBUG").is_ok()
}

const DISCONNECT_JS: &str = "try { if (typeof bLaunchVMedia !== 'undefined' && bLaunchVMedia) { disconnectVM(); setTimeout(function () { try { disconnectKVM(); } catch (e) {} }, 1200); } else { disconnectKVM(); } } catch (e) { try { disconnectKVM(); } catch (e2) {} }";

/// Close the console the way Dell's own Disconnect Viewer button does: call the viewer's
/// disconnectKVM(), which sends the "close connection" messages so the iDRAC ends the Virtual
/// Console session, give it a moment, and only then close the view (just killing it leaves the
/// Virtual Console session on the iDRAC for minutes). Then log the web session out. Works for
/// the embedded view and the separate window. Blocks for about 3.7 seconds.
#[cfg(target_os = "ios")]
pub fn close_window(app: &AppHandle) {
    if crate::html5_ios::is_open() {
        let _ = crate::html5_ios::eval(app, DISCONNECT_JS.to_string());
        std::thread::sleep(Duration::from_millis(3700));
    }
    crate::html5_ios::close(app);
    logout_all();
}

#[cfg(not(target_os = "ios"))]
pub fn close_window(app: &AppHandle) {
    let Some(wv) = app.get_webview(LABEL) else { return };
    // an active Virtual Media session is ended first (as the page's own Disconnect Viewer button does:
    // disconnectVM(); disconnectKVM()), or the iDRAC keeps it and refuses virtual media next time
    let _ = wv.eval(DISCONNECT_JS);
    std::thread::sleep(Duration::from_millis(3700));
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.destroy();
    } else {
        let _ = wv.close();
        restore_main_layout(app);
    }
    destroy_popups(app);
    logout_all();
}

/// Close any certificate pop-up windows still open.
#[cfg(not(target_os = "ios"))]
fn destroy_popups(app: &AppHandle) {
    for (label, win) in app.webview_windows() {
        if label.starts_with("html5popup") {
            let _ = win.destroy();
        }
    }
}

/// The script that gives Dell's viewer page the window.opener it expects. The page is written as
/// a pop-up of the iDRAC web interface and reads its language strings from
/// window.opener.top.localeObj, so provide that before its scripts run.
fn opener_script(locale: &str) -> String {
    format!(
        "try {{ Object.defineProperty(window, 'opener', {{ configurable: true, value: {{ top: {{ localeObj: {locale}, htmlViewerWindow: null }} }} }}); }} catch (e) {{}}\n{VM_FILE_SCRIPT}"
    )
}

/// Script run in the console page before its own: Dell's page wants a fake opener window; the iLO's
/// reads its session key from a `sessionKey` cookie with JavaScript (`iLO.getSessionKey()`), so
/// the page sets that cookie itself too (the native cookie set from here was not found by it).
fn page_script(console: &Console) -> String {
    match console.vendor {
        Vendor::Dell => opener_script(&console.locale),
        Vendor::Hpe => {
            let (name, value) = console.session.cookie.split_once('=').unwrap_or(("sessionKey", ""));
            let ok = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if ok(name) && ok(value) {
                // With BOBCAT_DEBUG the page also reports to the relay's log whether it can see the cookie, key
                // events, clicks and focus changes (type harmless keys only, they are written to the log).
                let diag = if debug_on() {
                    "document.addEventListener('DOMContentLoaded', function () { try { fetch('/__bobcat?cookie=' + (document.cookie.indexOf('sessionKey=') >= 0) + '&len=' + document.cookie.length); } catch (e) {} });\n\
                     (function () { var send = function (q) { try { fetch('/__bobcat?' + q); } catch (e) {} };\
                      window.addEventListener('keydown', function (e) { send('keydown=' + encodeURIComponent(e.code || e.key) + '&hasFocus=' + document.hasFocus()); }, true);\
                      window.addEventListener('keyup', function (e) { send('keyup=' + encodeURIComponent(e.code || e.key)); }, true);\
                      window.addEventListener('mousedown', function () { send('mousedown&hasFocus=' + document.hasFocus() + '&active=' + (document.activeElement && document.activeElement.tagName)); }, true);\
                      window.addEventListener('focus', function () { send('window-focus'); }, true);\
                      window.addEventListener('blur', function () { send('window-blur'); }, true); })();"
                } else {
                    ""
                };
                // the page's title bar shows window.location.hostname, which is the local relay's 127.0.0.1: show the iLO instead
                let host = &console.session.ip;
                let host_ok = host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':');
                let title = if host_ok {
                    format!("var t = 0, fix = setInterval(function () {{ var e = document.querySelector('.middleControl'); if (e && e.textContent === '127.0.0.1') {{ e.textContent = '{host}'; }} if (++t > 60) clearInterval(fix); }}, 500);\n")
                } else {
                    String::new()
                };
                format!("try {{ document.cookie = '{name}={value}; path=/; secure'; }} catch (e) {{}}\n{title}{diag}")
            } else {
                String::new()
            }
        }
    }
}

/// The viewer's Virtual Media dialog enables its "Map Device" button from a `change` event on its
/// file inputs. In the embedded web view that event does not arrive after the native file dialog
/// (the input holds the file, the page never hears about it), so look at the inputs a few times a
/// second and do what the page's handler would have done for a file it has not seen yet.
const VM_FILE_SCRIPT: &str = r#"(function () {
  setInterval(function () {
    for (var n = 0; n < 2; n++) {
      try {
        var input = document.getElementById('fileDisk' + n), btn = document.getElementById('btnMapDisk' + n);
        if (!input || !btn || !input.files || input.files.length === 0 || typeof mapDeviceButtonEnabled !== 'function') continue;
        var file = input.files[0];
        if (window['fileBlob' + n] === file) continue;
        window['fileBlob' + n] = file;
        window['fileName' + n] = file.name;
        mapDeviceButtonEnabled(btn, true);
      } catch (e) {}
    }
  }, 400);
})();"#;

/// The viewer opens a small window to the console server's own address (https://<ip>:5900) so the
/// browser can trust its certificate, pings it with postMessage and waits for the page to answer.
/// Allow exactly that: a window to this iDRAC, linked to the console view (so window.opener and
/// postMessage work), with the same pinned-certificate check. Anything else is denied.
#[cfg(not(target_os = "ios"))]
fn new_window_handler(app: AppHandle, ip: String) -> impl Fn(Url, NewWindowFeatures) -> NewWindowResponse<tauri::Wry> + Send + 'static {
    move |url, features| {
        if debug_on() {
            eprintln!("[bobcat] the console page asked for a new window: {url}");
        }
        if url.host_str() != Some(ip.as_str()) {
            if debug_on() {
                eprintln!("[bobcat] denied (not the iDRAC's address)");
            }
            return NewWindowResponse::Deny;
        }
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::SeqCst);
        match WebviewWindowBuilder::new(&app, format!("html5popup{n}"), WebviewUrl::External("about:blank".parse().unwrap()))
            .window_features(features)
            // macOS: the window only exists to answer the viewer's ping, so keep it out of sight
            // (BOBCAT_SHOW_POPUP=1 shows it again if the console fails to connect)
            .visible(!cfg!(target_os = "macos") || std::env::var("BOBCAT_SHOW_POPUP").is_ok())
            .title(format!("iDRAC console - {ip} (certificate)"))
            .on_page_load(|w, payload| {
                if debug_on() {
                    eprintln!("[bobcat] popup {:?}: {}", payload.event(), payload.url());
                }
                // The page answers the viewer's ping and then calls window.close(), which does not
                // close a window the app created. Once it has had ample time to answer (the viewer
                // pings every 250ms), close the window ourselves.
                if let tauri::webview::PageLoadEvent::Finished = payload.event() {
                    let w = w.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(3));
                        let _ = w.destroy();
                    });
                }
            })
            .build()
        {
            Ok(window) => {
                pin_webview_tls(window.as_ref());
                NewWindowResponse::Create { window }
            }
            Err(e) => {
                if debug_on() {
                    eprintln!("[bobcat] could not create the window: {e}");
                }
                NewWindowResponse::Deny
            }
        }
    }
}

#[cfg(not(target_os = "ios"))]
fn page_log(event: &str, payload: &tauri::webview::PageLoadPayload<'_>) {
    if debug_on() {
        eprintln!("[bobcat] {event} {:?}: {}", payload.event(), payload.url().as_str().split('?').next().unwrap_or(""));
    }
}

/// On Linux a child web view is packed into the window's vertical box (it is not positioned).
/// WebKit's own natural height is "the whole window", so a size request on the main page is only a
/// minimum; instead put the main page (toolbar and status bar) in a plain container of fixed height
/// at the top, and let the console view take all the space below it.
#[cfg(target_os = "linux")]
const STRIP: &str = "bobcat-strip";

#[cfg(target_os = "linux")]
fn apply_embedded_layout(app: &AppHandle) {
    use gtk::prelude::*;
    let top = TOP_HEIGHT.load(Ordering::SeqCst);
    let Some(console) = app.get_webview(LABEL) else { return };
    let _ = console.with_webview(move |pw| {
        let console_w: gtk::Widget = pw.inner().upcast();
        let Some(vbox) = console_w.parent().and_then(|p| p.downcast::<gtk::Box>().ok()) else { return };
        for child in vbox.children() {
            if child == console_w {
                continue;
            }
            let strip: gtk::Widget = if child.widget_name() == STRIP {
                child
            } else {
                let eb = gtk::EventBox::new();
                eb.set_widget_name(STRIP);
                vbox.remove(&child);
                eb.add(&child);
                vbox.pack_start(&eb, false, true, 0);
                eb.show();
                eb.upcast()
            };
            if top > 0 {
                strip.set_size_request(-1, top);
            }
            vbox.set_child_packing(&strip, false, true, 0, gtk::PackType::Start);
            vbox.reorder_child(&strip, 0);
        }
        vbox.set_child_packing(&console_w, true, true, 0, gtk::PackType::Start);
        console_w.set_size_request(-1, -1);
        if debug_on() {
            // log the real sizes GTK gives the pieces (after it has laid them out)
            let vbox = vbox.clone();
            let console_w = console_w.clone();
            gtk::glib::timeout_add_local_once(Duration::from_millis(800), move || {
                eprintln!("[bobcat] layout: requested top strip height {top}");
                for child in vbox.children() {
                    let a = child.allocation();
                    let which = if child == console_w { "console view" } else { "toolbar strip" };
                    eprintln!("[bobcat] layout: {which} at y={} size {}x{} (in a {}x{} box)", a.y(), a.width(), a.height(), vbox.allocated_width(), vbox.allocated_height());
                }
            });
        }
    });
}

/// Give the main page the whole window back (after the console view is gone).
#[cfg(target_os = "linux")]
fn restore_main_layout(app: &AppHandle) {
    use gtk::prelude::*;
    let Some(main) = app.get_webview("main") else { return };
    let _ = main.with_webview(|pw| {
        let w: gtk::Widget = pw.inner().upcast();
        let Some(parent) = w.parent() else { return };
        if parent.widget_name() == STRIP {
            let Some(vbox) = parent.parent().and_then(|p| p.downcast::<gtk::Box>().ok()) else { return };
            if let Ok(strip) = parent.clone().downcast::<gtk::Container>() {
                strip.remove(&w);
            }
            vbox.remove(&parent);
            vbox.pack_start(&w, true, true, 0);
            vbox.reorder_child(&w, 0);
            if debug_on() {
                let (w2, vbox2) = (w.clone(), vbox.clone());
                gtk::glib::timeout_add_local_once(Duration::from_millis(800), move || {
                    let a = w2.allocation();
                    eprintln!("[bobcat] layout restored: main page {}x{} in a {}x{} box, {} child(ren)", a.width(), a.height(), vbox2.allocated_width(), vbox2.allocated_height(), vbox2.children().len());
                });
            }
        } else if let Ok(vbox) = parent.downcast::<gtk::Box>() {
            vbox.set_child_packing(&w, true, true, 0, gtk::PackType::Start);
        }
        w.set_size_request(-1, -1);
    });
}

/// On macOS a child web view is positioned by its frame, so the main page keeps the whole window and
/// the console view is placed over its empty middle: below the toolbar, above the status bar.
/// Called again whenever the window or the toolbar changes size.
#[cfg(target_os = "macos")]
fn apply_embedded_layout(app: &AppHandle) {
    let Some(console) = app.get_webview(LABEL) else { return };
    if console.window().label() != "main" {
        return; // the console is in a window of its own
    }
    let top = BAR_HEIGHT.load(Ordering::SeqCst).max(0) as f64;
    let status = (TOP_HEIGHT.load(Ordering::SeqCst) - BAR_HEIGHT.load(Ordering::SeqCst)).max(0) as f64;
    mac_layout::place(&console, top, status);
}

/// The macOS frame maths, run on the main thread. The window's content view runs under the title
/// bar (the window and content view frames are the same size), while WebKit lays the main page out
/// below it, so a child frame measured from the top of the view sits one title-bar height too high
/// relative to the page. Add that height (the view height minus `contentLayoutRect`) to the top.
#[cfg(target_os = "macos")]
mod mac_layout {
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct Pt { x: f64, y: f64 }
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct Sz { w: f64, h: f64 }
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct Rc { o: Pt, s: Sz }
    unsafe impl Encode for Pt { const ENCODING: Encoding = Encoding::Struct("CGPoint", &[Encoding::Double, Encoding::Double]); }
    unsafe impl Encode for Sz { const ENCODING: Encoding = Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]); }
    unsafe impl Encode for Rc { const ENCODING: Encoding = Encoding::Struct("CGRect", &[Pt::ENCODING, Sz::ENCODING]); }

    pub fn place(console: &tauri::Webview, top: f64, status: f64) {
        let _ = console.with_webview(move |pw| unsafe {
            let wk = pw.inner() as *mut AnyObject;
            let parent: *mut AnyObject = msg_send![wk, superview];
            let window: *mut AnyObject = msg_send![wk, window];
            if parent.is_null() || window.is_null() {
                return;
            }
            let pframe: Rc = msg_send![parent, frame];
            let layout: Rc = msg_send![window, contentLayoutRect];
            let title = (pframe.s.h - layout.s.h).max(0.0);
            let (w, view_h) = (pframe.s.w, pframe.s.h);
            let height = (view_h - title - top - status).max(100.0);
            // the parent is not flipped: origin y counts from the bottom of the view
            let frame = Rc { o: Pt { x: 0.0, y: status }, s: Sz { w, h: height } };
            let _: () = msg_send![wk, setFrame: frame];
            if super::debug_on() {
                eprintln!("[bobcat] layout: view {w}x{view_h}, title bar {title}, toolbar {top}, status bar {status}, console {w}x{height} at bottom {status}");
            }
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn restore_main_layout(_app: &AppHandle) {}
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios")))]
fn apply_embedded_layout(_app: &AppHandle) {}

/// iOS: the console view is laid over the main page between the toolbar and the status bar.
#[cfg(target_os = "ios")]
fn apply_embedded_layout(app: &AppHandle) {
    let bar = BAR_HEIGHT.load(Ordering::SeqCst).max(0) as f64;
    let status = (TOP_HEIGHT.load(Ordering::SeqCst) - BAR_HEIGHT.load(Ordering::SeqCst)).max(RESERVE.load(Ordering::SeqCst)).max(0) as f64;
    crate::html5_ios::place(app, bar, status);
}

/// Wait until the main thread has run everything queued for this web view so far. with_webview
/// runs later on the main thread, so without this the certificate check added by pin_webview_tls
/// would not be in place for the first navigation. Never call it from the main thread.
#[cfg(not(target_os = "ios"))]
fn wait_for_main_thread(webview: &tauri::Webview) {
    let (tx, rx) = std::sync::mpsc::channel();
    if webview.with_webview(move |_| {
        let _ = tx.send(());
    }).is_ok() {
        let _ = rx.recv_timeout(Duration::from_secs(5));
    }
}

#[cfg(not(target_os = "ios"))]
fn set_session_cookie(webview: &tauri::Webview, ip: &str, session: &WebSession) -> Result<(), String> {
    let cookie = session.cookie.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or("bad cookie")?;
    webview
        .set_cookie(Cookie::build(cookie).domain(ip.to_string()).path("/").secure(true).http_only(session.vendor == Vendor::Dell).build())
        .map_err(|e| e.to_string())
}

/// The console as a child view inside the main window, under the toolbar.
#[cfg(not(target_os = "ios"))]
fn open_embedded(app: &AppHandle, ip: &str, console: &Console) -> Result<(), String> {
    let main = app.get_window("main").ok_or("no main window")?;
    let scale = main.scale_factor().map_err(|e| e.to_string())?;
    let inner = main.inner_size().map_err(|e| e.to_string())?;
    let (w, h) = (inner.width as f64 / scale, inner.height as f64 / scale);
    let top = TOP_HEIGHT.load(Ordering::SeqCst).max(0) as f64;
    let builder = WebviewBuilder::new(LABEL, WebviewUrl::External("about:blank".parse().unwrap()))
        .initialization_script(page_script(console))
        .on_new_window(new_window_handler(app.clone(), ip.to_string()))
        .on_page_load(|_w, payload| page_log("page", &payload));
    let webview = main
        .add_child(builder, LogicalPosition::new(0.0, top), LogicalSize::new(w, (h - top).max(100.0)))
        .map_err(|e| e.to_string())?;
    pin_webview_tls(&webview);
    wait_for_main_thread(&webview);
    // macOS: Tauri would rescale the view with the window by its own proportions; the layout
    // is applied explicitly instead (see apply_embedded_layout)
    #[cfg(target_os = "macos")]
    let _ = webview.set_auto_resize(false);
    apply_embedded_layout(app);
    set_session_cookie(&webview, &console.web_host, &console.session)?;
    webview.navigate(console.url.parse().map_err(|e| format!("{e}"))?).map_err(|e| e.to_string())?;
    Ok(())
}

/// The console in a window of its own (the fallback when embedding is not possible).
#[cfg(not(target_os = "ios"))]
fn open_window(app: &AppHandle, ip: &str, console: &Console) -> Result<(), String> {
    let win = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External("about:blank".parse().unwrap()))
        .title(format!("{} console - {ip}", console.vendor.name()))
        .inner_size(1100.0, 840.0)
        .initialization_script(page_script(console))
        .on_new_window(new_window_handler(app.clone(), ip.to_string()))
        .on_page_load(|_w, payload| page_log("page", &payload))
        .build()
        .map_err(|e| e.to_string())?;
    pin_webview_tls(win.as_ref());
    wait_for_main_thread(win.as_ref());
    let app_for_close = app.clone();
    win.on_window_event(move |event| {
        // the user closed the window: disconnect the viewer properly first
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            disconnect_in_background(&app_for_close);
        }
    });
    let cookie_result = set_session_cookie(win.as_ref(), &console.web_host, &console.session);
    if debug_on() {
        eprintln!("[bobcat] set cookie: {cookie_result:?}");
    }
    cookie_result?;
    let nav_result = win.navigate(console.url.parse().map_err(|e| format!("{e}"))?).map_err(|e| e.to_string());
    if debug_on() {
        eprintln!("[bobcat] navigate to {}: {nav_result:?}", console.url.split('?').next().unwrap_or(""));
    }
    nav_result?;
    Ok(())
}

fn open(app: &AppHandle, ip: &str, user: &str, pass: &str, remember: bool) -> Result<(), String> {
    close_window(app);
    crate::status(app, format!("looking at {ip}..."));
    let vendor = ilo::detect(ip)?;
    crate::status(app, format!("logging in to the {} at {ip}...", vendor.name()));
    let console = match vendor {
        Vendor::Dell => login(ip, user, pass),
        Vendor::Hpe => ilo::login(ip, user, pass),
    }
    .map_err(|e| {
        logout_all(); // a half-finished login must not leave a session behind
        e
    })?;
    if remember {
        crate::keychain::remember(user, ip, pass);
    }
    keep_alive(console.session.clone());
    // iOS: a native web view laid over the main page (html5_ios.rs); no window of its own to fall back to
    #[cfg(target_os = "ios")]
    let embedded = {
        crate::html5_ios::open(app, ip, &console, &page_script(&console)).map_err(|e| {
            logout_all();
            e
        })?;
        true
    };
    // the embedded child view is only laid out on Linux and macOS; elsewhere use a window of its own
    #[cfg(not(target_os = "ios"))]
    let embedded = {
        let embedded_result = if cfg!(any(target_os = "linux", target_os = "macos")) {
            open_embedded(app, ip, &console)
        } else {
            Err("embedding is only implemented on Linux and macOS".to_string())
        };
        match embedded_result {
            Ok(()) => true,
            Err(e) => {
                if debug_on() {
                    eprintln!("[bobcat] could not embed the console ({e}); using a separate window");
                }
                // clean up a half-made child before falling back
                if let Some(wv) = app.get_webview(LABEL) {
                    let _ = wv.close();
                    restore_main_layout(app);
                }
                open_window(app, ip, &console).map_err(|e| {
                    logout_all();
                    e
                })?;
                false
            }
        }
    };
    if let Ok(spec) = std::env::var("BOBCAT_TEST_SNAPSHOT") {
        // "<seconds>:<directory>": save PNGs of the console and main page after that long (testing)
        if let Some((secs, dir)) = spec.split_once(':') {
            let (secs, dir, app) = (secs.parse::<u64>().unwrap_or(30), dir.to_string(), app.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(secs));
                for label in [LABEL, "main"] {
                    match crate::html5_tools::snapshot_png(&app, label, None) {
                        Ok(png) => {
                            let _ = std::fs::write(format!("{dir}/{label}.png"), png);
                            eprintln!("[bobcat] test: saved {dir}/{label}.png");
                        }
                        Err(e) => eprintln!("[bobcat] test: snapshot of {label} failed: {e}"),
                    }
                }
            });
        }
    }
    // Test hooks: "<seconds>:<value>" runs paste (value = text, taken from the clipboard), copy
    // (value ignored) or zoom (value = factor) in the console after that long.
    for (var, action) in [("BOBCAT_TEST_PASTE", "paste"), ("BOBCAT_TEST_COPY", "copy"), ("BOBCAT_TEST_ZOOM", "zoom")] {
        if let Ok(spec) = std::env::var(var) {
            let (secs, value) = spec.split_once(':').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((spec.clone(), String::new()));
            let app = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(secs.parse().unwrap_or(30)));
                let r = match action {
                    "paste" => crate::with_clip(|c| c.set_text(value.clone()))
                        .and_then(|_| crate::html5_tools::paste_from_clipboard(&app).map(|n| format!("pasted {n} characters"))),
                    "copy" => crate::html5_tools::copy_text(&app),
                    _ => crate::html5_tools::zoom(&app, value.parse().unwrap_or(1.0)).map(|_| format!("zoom {value}")),
                };
                eprintln!("[bobcat] test {action}: {r:?}");
            });
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(spec) = std::env::var("BOBCAT_TEST_JS") {
        // "<seconds>:<javascript expression>": evaluate it in the console page and log the result
        if let Some((secs, js)) = spec.split_once(':') {
            let (secs, js, app) = (secs.parse::<u64>().unwrap_or(30), js.to_string(), app.clone());
            // BOBCAT_TEST_JS_EVERY=<seconds> repeats it until the program ends
            let every = std::env::var("BOBCAT_TEST_JS_EVERY").ok().and_then(|v| v.parse::<u64>().ok());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(secs));
                loop {
                    eprintln!("[bobcat] test js: {:?}", crate::html5_tools::run_js_pub(&app, js.clone()));
                    match every {
                        Some(n) => std::thread::sleep(Duration::from_secs(n.max(1))),
                        None => break,
                    }
                }
            });
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(spec) = std::env::var("BOBCAT_TEST_MAINJS") {
        // like BOBCAT_TEST_JS but in the main (toolbar) page
        if let Some((secs, js)) = spec.split_once(':') {
            let (secs, js, app) = (secs.parse::<u64>().unwrap_or(30), js.to_string(), app.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(secs));
                eprintln!("[bobcat] test main js: {:?}", crate::html5_tools::run_js_in(&app, "main", js));
            });
        }
    }
    let (ip2, user2, pass2) = (ip.to_string(), user.to_string(), pass.to_string());
    if let Some(secs) = std::env::var("BOBCAT_TEST_DISCONNECT").ok().and_then(|v| v.parse::<u64>().ok()) {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(secs));
            eprintln!("[bobcat] test: disconnecting now");
            close_window(&app);
            std::thread::sleep(Duration::from_millis(1500));
            if std::env::var("BOBCAT_TEST_RECONNECT").is_ok() {
                eprintln!("[bobcat] test: connecting again");
                if let Err(e) = open(&app, &ip2, &user2, &pass2, false) {
                    eprintln!("[bobcat] test: reconnect failed: {e}");
                }
            }
        });
    }
    crate::status(app, if embedded { format!("HTML5 console of {ip} ({})", vendor.name()) } else { format!("HTML5 console of {ip} ({}) opened in its own window", vendor.name()) });
    Ok(())
}

fn disconnect_in_background(app: &AppHandle) {
    if !CLOSING.swap(true, Ordering::SeqCst) {
        let app = app.clone();
        std::thread::spawn(move || {
            close_window(&app);
            CLOSING.store(false, Ordering::SeqCst);
        });
    }
}

#[tauri::command]
pub fn connect_html5(app: AppHandle, ip: String, user: String, pass: String, remember: bool) {
    std::thread::spawn(move || {
        if let Err(e) = open(&app, &ip, &user, &pass, remember) {
            crate::status(&app, format!("error: {e}"));
        }
    });
}

#[tauri::command]
pub fn disconnect_html5(app: AppHandle) {
    disconnect_in_background(&app);
}

/// iOS: the space the on-screen keyboard panel asked for at the bottom of the page.
#[allow(dead_code)]
pub(crate) fn reserve() -> i32 {
    RESERVE.load(Ordering::SeqCst)
}

/// The toolbar height, and the toolbar plus status bar height, as the page last reported them.
pub(crate) fn layout_heights() -> (f64, f64) {
    (BAR_HEIGHT.load(Ordering::SeqCst).max(0) as f64, TOP_HEIGHT.load(Ordering::SeqCst).max(0) as f64)
}

/// The main page reports how tall its toolbar and status bar are, so the console view can take
/// the rest of the window.
#[tauri::command]
pub fn html5_layout(app: AppHandle, height: i32, bar: Option<i32>, reserve: Option<i32>) {
    RESERVE.store(reserve.unwrap_or(0).max(0), Ordering::SeqCst);
    TOP_HEIGHT.store(height, Ordering::SeqCst);
    BAR_HEIGHT.store(bar.unwrap_or(height), Ordering::SeqCst);
    apply_embedded_layout(&app);
}
