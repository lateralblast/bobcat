//! Power and remote ISO (virtual media) for the HTML5 and Java protocols, on a Dell iDRAC or an HPE iLO, over
//! Redfish (an iLO 4 also over its older `/rest/v1`). Nothing is hard-coded per model: the system, the
//! manager and the virtual CD are found through the service root, and the reset types and media actions
//! the BMC lists decide what is sent. Unlike AMT's IDE-R the BMC pulls the image itself over HTTP(S), NFS or
//! CIFS, so an ISO on this computer is served over a small HTTP server (`iso_server`) that only the BMC may
//! read, under a random path, until Eject. The commands return at once; results reach the page as "bmc-note".

use crate::html5::{request, Resp};
use crate::ilo::{detect, Vendor};
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

#[derive(Serialize, Clone)]
struct Note {
    text: String,
    ok: bool,
}

fn note(app: &AppHandle, ok: bool, text: impl Into<String>) {
    let text = text.into();
    eprintln!("[bobcat] bmc: {text}");
    let _ = app.emit("bmc-note", Note { text, ok });
}

fn spawn(app: AppHandle, f: impl FnOnce(&AppHandle) -> Result<(), String> + Send + 'static) {
    thread::spawn(move || {
        if let Err(e) = f(&app) {
            note(&app, false, e);
        }
    });
}

// ---- Redfish client ------------------------------------------------------------------------

struct Bmc {
    ip: String,
    vendor: Vendor,
    auth: String,
}

impl Bmc {
    fn new(ip: &str, user: &str, pass: &str) -> Result<Bmc, String> {
        if pass.is_empty() {
            return Err("enter the password first".into());
        }
        let vendor = detect(ip)?;
        let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")));
        Ok(Bmc { ip: ip.to_string(), vendor, auth })
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(Resp, Value), String> {
        let extra = [
            ("Authorization", self.auth.clone()),
            ("Accept", "application/json".to_string()),
            ("OData-Version", "4.0".to_string()),
            ("Content-Type", "application/json".to_string()),
        ];
        let text = body.map(|b| b.to_string());
        let mut path = path.to_string();
        let mut r = request(&self.ip, method, &path, &extra, text.as_deref())?;
        // The iLO answers 308 for a path without its trailing slash (and the reverse).
        for _ in 0..3 {
            if !matches!(r.status, 301 | 302 | 307 | 308) {
                break;
            }
            let Some(loc) = r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.clone()) else { break };
            // Keep only the path: the address must stay the BMC's own.
            let rest = loc.split_once("://").map(|(_, h)| h).unwrap_or(&loc);
            let next = if loc.starts_with('/') { loc.clone() } else { rest.find('/').map(|i| rest[i..].to_string()).unwrap_or_default() };
            if next.is_empty() || next == path {
                break;
            }
            path = next;
            r = request(&self.ip, method, &path, &extra, text.as_deref())?;
        }
        if r.status == 401 {
            return Err(format!("the {} refused the user name or password", self.vendor.name()));
        }
        let v = serde_json::from_str(&r.text()).unwrap_or(Value::Null);
        Ok((r, v))
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        let (r, v) = self.call("GET", path, None)?;
        if r.status != 200 {
            return Err(format!("GET {path}: HTTP {}{}", r.status, message(&v)));
        }
        Ok(v)
    }

    /// POST or PATCH that must succeed.
    fn send(&self, method: &str, path: &str, body: &Value) -> Result<Value, String> {
        let (r, v) = self.call(method, path, Some(body))?;
        if !(200..300).contains(&r.status) {
            return Err(format!("{method} {path}: HTTP {}{}", r.status, message(&v)));
        }
        Ok(v)
    }

    /// The first member of a collection, as a path.
    fn first_member(&self, collection: &str) -> Result<String, String> {
        let c = self.get(collection)?;
        c.get("Members")
            .and_then(|m| m.as_array())
            .and_then(|m| m.first())
            .and_then(|m| m.get("@odata.id"))
            .and_then(|s| s.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("{collection} lists nothing"))
    }

    fn system(&self) -> Result<String, String> {
        self.first_member("/redfish/v1/Systems")
    }

    /// The virtual CD/DVD: (path of its resource, the resource).
    fn cd(&self) -> Result<(String, Value), String> {
        let mgr = self.first_member("/redfish/v1/Managers")?;
        let m = self.get(&mgr)?;
        let coll = m
            .pointer("/VirtualMedia/@odata.id")
            .and_then(|s| s.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}/VirtualMedia", mgr.trim_end_matches('/')));
        let list = self.get(&coll)?;
        let members: Vec<String> = list
            .get("Members")
            .and_then(|m| m.as_array())
            .map(|a| a.iter().filter_map(|m| m.get("@odata.id").and_then(|s| s.as_str()).map(str::to_string)).collect())
            .unwrap_or_default();
        let mut fallback = None;
        for path in &members {
            let v = self.get(path)?;
            let types: Vec<String> = v.get("MediaTypes").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect()).unwrap_or_default();
            if types.iter().any(|t| t == "CD" || t == "DVD") {
                return Ok((path.clone(), v));
            }
            if v.get("Id").and_then(|s| s.as_str()) == Some("CD") {
                fallback = Some((path.clone(), v));
            }
        }
        fallback.ok_or_else(|| "this BMC lists no virtual CD/DVD".to_string())
    }
}

/// ` (what the BMC says)` from a Redfish error body.
fn message(v: &Value) -> String {
    let m = v
        .pointer("/error/@Message.ExtendedInfo/0/Message")
        .or_else(|| v.pointer("/error/message"))
        .or_else(|| v.pointer("/Messages/0/Message"))
        .or_else(|| v.pointer("/error/code"))
        .and_then(|s| s.as_str())
        .unwrap_or("");
    if m.is_empty() { String::new() } else { format!(": {m}") }
}

fn hp_key(v: &Value) -> &'static str {
    if v.pointer("/Oem/Hpe").is_some() { "Hpe" } else { "Hp" }
}

fn action_target(v: &Value, name: &str) -> Option<String> {
    v.pointer("/Actions")?.as_object()?.iter().find(|(k, _)| k.ends_with(name)).and_then(|(_, a)| a.get("target")).and_then(|t| t.as_str()).map(str::to_string)
}

// ---- power ---------------------------------------------------------------------------------

fn power_state(b: &Bmc, sys: &str) -> Result<(String, Value), String> {
    let s = b.get(sys)?;
    let p = s.get("PowerState").and_then(|p| p.as_str()).unwrap_or("unknown").to_string();
    Ok((p, s))
}

/// `ResetType`s the system accepts, if it lists them.
fn reset_types(system: &Value) -> Vec<String> {
    system
        .pointer("/Actions/#ComputerSystem.Reset/ResetType@Redfish.AllowableValues")
        .or_else(|| system.pointer("/Actions/#ComputerSystem.Reset/ResetType@Redfish.AllowableValues"))
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn reset(b: &Bmc, sys: &str, system: &Value, prefer: &[&str]) -> Result<String, String> {
    let target = action_target(system, "ComputerSystem.Reset").unwrap_or_else(|| format!("{}/Actions/ComputerSystem.Reset", sys.trim_end_matches('/')));
    let allowed = reset_types(system);
    let kind = if allowed.is_empty() {
        prefer[0].to_string()
    } else {
        prefer.iter().find(|p| allowed.iter().any(|a| a == *p)).map(|p| p.to_string()).ok_or_else(|| format!("this server does not offer {} (it offers: {})", prefer.join(" or "), allowed.join(", ")))?
    };
    b.send("POST", &target, &json!({ "ResetType": kind }))?;
    Ok(kind)
}

fn wait_power(b: &Bmc, sys: &str, want: &str, secs: u64) -> bool {
    for _ in 0..secs / 2 {
        if power_state(b, sys).is_ok_and(|(p, _)| p == want) {
            return true;
        }
        thread::sleep(Duration::from_secs(2));
    }
    false
}

/// Which BMC it is, for the page: "idrac" or "ilo" (empty when it cannot tell).
#[tauri::command]
pub async fn bmc_vendor(ip: String) -> String {
    tauri::async_runtime::spawn_blocking(move || match detect(&ip) {
        Ok(Vendor::Dell) => "idrac",
        Ok(Vendor::Hpe) => "ilo",
        Err(_) => "",
    })
    .await
    .unwrap_or("")
    .to_string()
}

/// Power state, next-boot override and what the virtual CD holds.
#[tauri::command]
pub fn bmc_status(app: AppHandle, ip: String, user: String, pass: String) {
    spawn(app, move |app| {
        let b = Bmc::new(&ip, &user, &pass)?;
        let sys = b.system()?;
        let (power, s) = power_state(&b, &sys)?;
        let boot = s.pointer("/Boot/BootSourceOverrideEnabled").and_then(|v| v.as_str()).unwrap_or("");
        let target = s.pointer("/Boot/BootSourceOverrideTarget").and_then(|v| v.as_str()).unwrap_or("");
        let media = match b.cd() {
            Ok((_, v)) => match v.get("Image").and_then(|i| i.as_str()).filter(|i| !i.is_empty()) {
                Some(i) => format!("ISO mounted: {}", hide_token(i)),
                None => "no ISO mounted".to_string(),
            },
            Err(e) => e,
        };
        let next = if boot.is_empty() || boot == "Disabled" || target.is_empty() || target == "None" { String::new() } else { format!("; next start: {target} ({boot})") };
        note(app, true, format!("{} power {power}{next}; {media}", b.vendor.name()));
        Ok(())
    });
}

/// A power action: on, off (graceful or button press), off-hard, reset, cycle or nmi.
#[tauri::command]
pub fn bmc_power(app: AppHandle, ip: String, user: String, pass: String, action: String) {
    spawn(app, move |app| {
        let b = Bmc::new(&ip, &user, &pass)?;
        let sys = b.system()?;
        let (_, s) = power_state(&b, &sys)?;
        let done = match action.as_str() {
            "on" => reset(&b, &sys, &s, &["On"])?,
            "off" => reset(&b, &sys, &s, &["GracefulShutdown", "PushPowerButton"])?,
            "off-hard" => reset(&b, &sys, &s, &["ForceOff"])?,
            "reset" => reset(&b, &sys, &s, &["ForceRestart", "GracefulRestart"])?,
            "nmi" => reset(&b, &sys, &s, &["Nmi"])?,
            "cycle" => match reset(&b, &sys, &s, &["PowerCycle"]) {
                Ok(k) => k,
                Err(_) => {
                    // no cycle action: hold the power off, wait, switch on
                    reset(&b, &sys, &s, &["ForceOff"])?;
                    if !wait_power(&b, &sys, "Off", 30) {
                        return Err("the server did not switch off within 30 s".into());
                    }
                    reset(&b, &sys, &s, &["On"])?;
                    "ForceOff, then On".to_string()
                }
            },
            other => return Err(format!("unknown power action {other}")),
        };
        note(app, true, format!("{}: {done} sent", b.vendor.name()));
        Ok(())
    });
}

// ---- virtual media -------------------------------------------------------------------------

/// The BMC reads the image from a URL: a typed URL (http, https, nfs, cifs) is used as it is, a file on
/// this computer is served by `iso_server`.
fn image_url(app: &AppHandle, ip: &str, iso: &str) -> Result<String, String> {
    let lower = iso.to_ascii_lowercase();
    if ["http://", "https://", "nfs://", "cifs://", "smb://"].iter().any(|p| lower.starts_with(p)) {
        iso_server::stop();
        return Ok(iso.to_string());
    }
    let url = iso_server::serve(Path::new(iso), ip)?;
    note(app, true, format!("serving {} to the BMC at {url}", Path::new(iso).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    Ok(url)
}

fn hide_token(url: &str) -> String {
    // the random path part of our own server's URL is not interesting
    match url.strip_prefix("http://").and_then(|r| r.split_once('/')) {
        Some((host, path)) if path.matches('/').count() == 1 && iso_server::is_ours(host) => format!("http://{host}/{}", path.rsplit('/').next().unwrap_or("")),
        _ => url.to_string(),
    }
}

fn insert(b: &Bmc, iso_url: &str, boot: bool) -> Result<(), String> {
    let (path, v) = b.cd()?;
    if let Some(target) = action_target(&v, "VirtualMedia.InsertMedia") {
        let mut body = json!({ "Image": iso_url, "WriteProtected": true });
        if b.vendor == Vendor::Dell {
            body["Inserted"] = json!(true);
        }
        // a mounted image has to go first
        if v.get("Image").and_then(|i| i.as_str()).is_some_and(|i| !i.is_empty()) {
            eject_cd(b, &path, &v)?;
        }
        b.send("POST", &target, &body)?;
        return Ok(());
    }
    // iLO 4: the image is a property of the media resource
    let hp = hp_key(&v);
    let body = json!({ "Image": iso_url, "Oem": { hp: { "BootOnNextServerReset": boot } } });
    let (r, ev) = b.call("PATCH", &path, Some(&body))?;
    if (200..300).contains(&r.status) {
        return Ok(());
    }
    // older iLO 4 firmware: the pre-Redfish REST tree
    let rest = path.replacen("/redfish/v1", "/rest/v1", 1);
    let (r2, ev2) = b.call("PATCH", &rest, Some(&body))?;
    if (200..300).contains(&r2.status) {
        return Ok(());
    }
    Err(format!("the BMC did not take the image: PATCH {path}: HTTP {}{}; PATCH {rest}: HTTP {}{}", r.status, message(&ev), r2.status, message(&ev2)))
}

fn eject_cd(b: &Bmc, path: &str, v: &Value) -> Result<(), String> {
    if let Some(target) = action_target(v, "VirtualMedia.EjectMedia") {
        b.send("POST", &target, &json!({}))?;
        return Ok(());
    }
    let body = json!({ "Image": Value::Null });
    let (r, ev) = b.call("PATCH", path, Some(&body))?;
    if (200..300).contains(&r.status) {
        return Ok(());
    }
    let rest = path.replacen("/redfish/v1", "/rest/v1", 1);
    let (r2, _) = b.call("PATCH", &rest, Some(&body))?;
    if (200..300).contains(&r2.status) {
        return Ok(());
    }
    Err(format!("PATCH {path}: HTTP {}{}", r.status, message(&ev)))
}

/// Make the virtual CD hold `iso` (a URL, or a file on this computer that is served to the BMC). With
/// `boot` the next start is from it and the server is restarted (or switched on).
#[tauri::command]
pub fn bmc_mount(app: AppHandle, ip: String, user: String, pass: String, iso: String, boot: bool) {
    spawn(app, move |app| {
        let b = Bmc::new(&ip, &user, &pass)?;
        let url = image_url(app, &ip, iso.trim())?;
        insert(&b, &url, boot)?;
        let _ = app.emit("bmc-media", true);
        if !boot {
            note(app, true, format!("{}: ISO mounted{}", b.vendor.name(), if iso_server::running() { " (this computer serves it until you Eject)" } else { "" }));
            return Ok(());
        }
        let sys = b.system()?;
        let body = json!({ "Boot": { "BootSourceOverrideTarget": "Cd", "BootSourceOverrideEnabled": "Once" } });
        if let Err(e) = b.send("PATCH", &sys, &body) {
            // an iLO 4 already has BootOnNextServerReset; only an iDRAC needs this
            if b.vendor == Vendor::Dell {
                return Err(format!("the ISO is mounted but the next start could not be set to it: {e}"));
            }
        }
        let (power, s) = power_state(&b, &sys)?;
        let how = if power == "On" { reset(&b, &sys, &s, &["ForceRestart", "GracefulRestart"])? } else { reset(&b, &sys, &s, &["On"])? };
        note(app, true, format!("{}: ISO mounted, next start from it, {how} sent", b.vendor.name()));
        Ok(())
    });
}

/// Empty the virtual CD and stop serving a local file.
#[tauri::command]
pub fn bmc_eject(app: AppHandle, ip: String, user: String, pass: String) {
    spawn(app, move |app| {
        let b = Bmc::new(&ip, &user, &pass)?;
        let (path, v) = b.cd()?;
        let r = if v.get("Image").and_then(|i| i.as_str()).is_some_and(|i| !i.is_empty()) { eject_cd(&b, &path, &v) } else { Ok(()) };
        iso_server::stop();
        let _ = app.emit("bmc-media", false);
        r?;
        note(app, true, format!("{}: ISO ejected", b.vendor.name()));
        Ok(())
    });
}

// ---- serving a local ISO to the BMC --------------------------------------------------------

/// A small read-only HTTP server for one file: GET/HEAD with Range, a random path, and only the BMC's
/// address is answered.
mod iso_server {
    use super::*;

    struct Server {
        stop: Arc<AtomicBool>,
        addr: String,
    }
    static SERVER: Mutex<Option<Server>> = Mutex::new(None);

    pub fn stop() {
        if let Some(s) = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take() {
            s.stop.store(true, Ordering::SeqCst);
        }
    }

    pub fn running() -> bool {
        SERVER.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    pub fn is_ours(host: &str) -> bool {
        SERVER.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.addr == host)
    }

    /// Our address as the BMC sees it.
    fn local_address(bmc: IpAddr) -> Result<IpAddr, String> {
        let s = UdpSocket::bind(if bmc.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).map_err(|e| e.to_string())?;
        s.connect((bmc, 443)).map_err(|e| e.to_string())?;
        Ok(s.local_addr().map_err(|e| e.to_string())?.ip())
    }

    pub fn serve(file: &Path, bmc_ip: &str) -> Result<String, String> {
        stop();
        let meta = std::fs::metadata(file).map_err(|e| format!("{}: {e}", file.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a file", file.display()));
        }
        let bmc: IpAddr = bmc_ip.parse().map_err(|_| "the BMC address must be an IP address to serve a file to it (or type a URL)".to_string())?;
        let local = local_address(bmc)?;
        let listener = TcpListener::bind((if local.is_ipv4() { "0.0.0.0" } else { "::" }, 0)).map_err(|e| format!("cannot listen: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let mut raw = [0u8; 12];
        openssl::rand::rand_bytes(&mut raw).map_err(|e| e.to_string())?;
        let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let name: String = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "image.iso".into()).chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
        let host = if local.is_ipv4() { format!("{local}:{port}") } else { format!("[{local}]:{port}") };
        let path = format!("/{token}/{name}");
        let stop = Arc::new(AtomicBool::new(false));
        *SERVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Server { stop: stop.clone(), addr: host.clone() });
        let (file, size) = (file.to_path_buf(), meta.len());
        let want = path.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((conn, peer)) => {
                        if peer.ip() != bmc {
                            continue; // not the BMC: closed without an answer
                        }
                        let (file, want, stop) = (file.clone(), want.clone(), stop.clone());
                        thread::spawn(move || {
                            let _ = handle(conn, &file, size, &want, &stop);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
                    Err(_) => break,
                }
            }
        });
        Ok(format!("http://{host}{path}"))
    }

    fn handle(mut c: TcpStream, file: &PathBuf, size: u64, want: &str, stop: &AtomicBool) -> std::io::Result<()> {
        c.set_nonblocking(false)?;
        c.set_read_timeout(Some(Duration::from_secs(30)))?;
        c.set_write_timeout(Some(Duration::from_secs(60)))?;
        loop {
            // one request (the BMC may keep the connection for several)
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if c.read(&mut b)? == 0 || head.len() > 16384 {
                    return Ok(());
                }
                head.push(b[0]);
            }
            let text = String::from_utf8_lossy(&head).into_owned();
            let mut lines = text.lines();
            let mut first = lines.next().unwrap_or("").split_whitespace();
            let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
            let range = lines.filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("range")).map(|(_, v)| v.trim().to_string());
            let close = text.to_ascii_lowercase().contains("connection: close");
            if path != want || !(method == "GET" || method == "HEAD") {
                c.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                return Ok(());
            }
            let (mut start, mut end) = (0u64, size.saturating_sub(1));
            let mut partial = false;
            if let Some(r) = range.as_deref().and_then(|r| r.strip_prefix("bytes=")) {
                let (a, z) = r.split_once('-').unwrap_or(("", ""));
                match (a.parse::<u64>(), z.parse::<u64>()) {
                    (Ok(a), Ok(z)) => (start, end) = (a, z.min(size.saturating_sub(1))),
                    (Ok(a), Err(_)) => start = a,
                    (Err(_), Ok(n)) => start = size.saturating_sub(n),
                    _ => {}
                }
                partial = true;
                if start >= size || start > end {
                    c.write_all(format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\n\r\n").as_bytes())?;
                    continue;
                }
            }
            let len = end + 1 - start;
            let status = if partial { "206 Partial Content" } else { "200 OK" };
            let mut h = format!("HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\nContent-Length: {len}\r\n");
            if partial {
                h.push_str(&format!("Content-Range: bytes {start}-{end}/{size}\r\n"));
            }
            h.push_str("\r\n");
            c.write_all(h.as_bytes())?;
            if method == "GET" {
                let mut f = std::fs::File::open(file)?;
                f.seek(SeekFrom::Start(start))?;
                let mut left = len;
                let mut buf = vec![0u8; 256 * 1024];
                while left > 0 {
                    if stop.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    let cap = left.min(buf.len() as u64) as usize;
                    let n = f.read(&mut buf[..cap])?;
                    if n == 0 {
                        return Ok(());
                    }
                    c.write_all(&buf[..n])?;
                    left -= n as u64;
                }
            }
            if close {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(addr: &str, req: &str) -> Vec<u8> {
        let mut c = TcpStream::connect(addr).unwrap();
        c.write_all(req.as_bytes()).unwrap();
        let mut out = Vec::new();
        c.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn iso_server_serves_ranges_only_on_its_path() {
        let dir = std::env::temp_dir().join(format!("bobcat-iso-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.iso");
        std::fs::write(&file, (0..=255u8).collect::<Vec<_>>()).unwrap();
        let url = iso_server::serve(&file, "127.0.0.1").unwrap();
        let rest = url.strip_prefix("http://").unwrap();
        let (host, path) = rest.split_once('/').unwrap();
        let path = format!("/{path}");
        assert!(path.ends_with("/a_b.iso"));
        let all = fetch(host, &format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
        assert!(all.starts_with(b"HTTP/1.1 200 OK"));
        assert!(all.ends_with(&(0..=255u8).collect::<Vec<_>>()));
        let part = fetch(host, &format!("GET {path} HTTP/1.1\r\nHost: x\r\nRange: bytes=10-19\r\nConnection: close\r\n\r\n"));
        assert!(part.starts_with(b"HTTP/1.1 206"));
        assert!(part.ends_with(&(10..20u8).collect::<Vec<_>>()));
        let head = fetch(host, &format!("HEAD {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
        assert!(String::from_utf8_lossy(&head).contains("Content-Length: 256"));
        let bad = fetch(host, "GET /nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        assert!(bad.starts_with(b"HTTP/1.1 404"));
        iso_server::stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
