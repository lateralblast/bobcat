// bobcat: the HTML5 console on iOS
// License: CC BY-NC-SA 4.0 (see LICENSE.md)
//
// Tauri has no child web views on iOS (`Window::add_child` is desktop only), so the console is a
// second, native WKWebView that is added next to the main page's web view and laid over the area
// between the toolbar and the status bar (the macOS child view in `html5.rs` does the same job).
// It has its own navigation delegate, which does what `mac_tls` does for Tauri's web views on
// macOS: accept the BMC's certificate only when it is the pinned one. The delegate also answers
// the pop-up window the Dell viewer opens, and logs why a navigation fails.
//
// Everything that touches UIKit runs on the main thread, through `with_webview` of the main page.

use std::ffi::CString;
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

use objc2::encode::{Encode, Encoding};
use objc2::ffi::class_addMethod;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use tauri::{AppHandle, Manager};

use crate::html5::{debug_on, layout_heights, mac_tls, Console};

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Sz {
    w: f64,
    h: f64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Rc {
    o: Pt,
    s: Sz,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Ins {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}
unsafe impl Encode for Pt {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[Encoding::Double, Encoding::Double]);
}
unsafe impl Encode for Sz {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]);
}
unsafe impl Encode for Rc {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[Pt::ENCODING, Sz::ENCODING]);
}
unsafe impl Encode for Ins {
    const ENCODING: Encoding = Encoding::Struct("UIEdgeInsets", &[Encoding::Double, Encoding::Double, Encoding::Double, Encoding::Double]);
}

/// Touch becomes mouse events, and a soft keyboard with the keys iOS lacks (injected into the console page).
const INPUT_JS: &str = include_str!("ios_console_input.js");

/// The console's WKWebView (a retained pointer, 0 when there is none).
static CONSOLE: Mutex<usize> = Mutex::new(0);
/// Pop-up views the viewer asked for, kept until they are removed.
static POPUPS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// The navigation/UI delegate (one instance for every view, never freed: web views only keep a weak reference).
static DELEGATE: Mutex<usize> = Mutex::new(0);
/// The BMC's address: a pop-up to any other host is refused.
static HOST: Mutex<String> = Mutex::new(String::new());
static APP: Mutex<Option<AppHandle>> = Mutex::new(None);

fn ns(s: &str) -> Retained<AnyObject> {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

unsafe fn text(s: *mut AnyObject) -> String {
    if s.is_null() {
        return String::new();
    }
    let p: *const std::ffi::c_char = unsafe { msg_send![s, UTF8String] };
    if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

/// Run `f` on the main thread with the main page's WKWebView and wait for it.
fn on_main<T: Send + 'static>(app: &AppHandle, f: impl FnOnce(*mut AnyObject) -> T + Send + 'static) -> Result<T, String> {
    let main = app.get_webview("main").ok_or("no main web view")?;
    let (tx, rx) = mpsc::channel();
    main.with_webview(move |pw| {
        let _ = tx.send(f(pw.inner() as *mut AnyObject));
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "the main web view did not answer".to_string())
}

/// The delegate class and its one instance.
unsafe fn delegate() -> *mut AnyObject {
    let mut g = DELEGATE.lock().unwrap();
    if *g != 0 {
        return *g as *mut AnyObject;
    }
    let superclass = AnyClass::get(c"NSObject").unwrap();
    let class = ClassBuilder::new(c"BobcatConsoleDelegate", superclass).expect("delegate class").register();
    let cls = class as *const AnyClass as *mut AnyClass;
    unsafe {
        let add = |sel: Sel, imp: unsafe extern "C-unwind" fn(), types: &std::ffi::CStr| {
            if !class_addMethod(cls, sel, imp, types.as_ptr()).as_bool() {
                eprintln!("[bobcat] could not add {sel:?} to the console delegate");
            }
        };
        add(
            sel!(webView:didReceiveAuthenticationChallenge:completionHandler:),
            std::mem::transmute(mac_tls::challenge as mac_tls::Challenge),
            c"v@:@@@?",
        );
        for s in [sel!(webView:didStartProvisionalNavigation:), sel!(webView:didReceiveServerRedirectForProvisionalNavigation:)] {
            add(s, std::mem::transmute(mac_tls::started as mac_tls::Started), c"v@:@@");
        }
        for s in [sel!(webView:didFailProvisionalNavigation:withError:), sel!(webView:didFailNavigation:withError:)] {
            add(s, std::mem::transmute(mac_tls::failed as mac_tls::Failed), c"v@:@@@");
        }
        add(
            sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:),
            std::mem::transmute(new_view as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, *mut AnyObject) -> *mut AnyObject),
            c"@@:@@@@",
        );
    }
    let obj: *mut AnyObject = unsafe { msg_send![class as &AnyClass, new] };
    *g = obj as usize;
    obj
}

/// WKUIDelegate: the viewer page opens a pop-up of the BMC's web interface (it only has to answer
/// the viewer's ping). Give it a hidden view that is removed again after a few seconds.
extern "C" fn new_view(_this: *mut AnyObject, _cmd: Sel, webview: *mut AnyObject, config: *mut AnyObject, action: *mut AnyObject, _features: *mut AnyObject) -> *mut AnyObject {
    unsafe {
        let request: *mut AnyObject = msg_send![action, request];
        let url: *mut AnyObject = if request.is_null() { std::ptr::null_mut() } else { msg_send![request, URL] };
        let host = if url.is_null() { String::new() } else { text(msg_send![url, host]) };
        if debug_on() {
            eprintln!("[bobcat] the console page asked for a new window: {host}");
        }
        if host != *HOST.lock().unwrap() || config.is_null() {
            return std::ptr::null_mut();
        }
        let alloc: Allocated<AnyObject> = msg_send![class!(WKWebView), alloc];
        let zero = Rc { o: Pt { x: 0.0, y: 0.0 }, s: Sz { w: 0.0, h: 0.0 } };
        let popup: Retained<AnyObject> = msg_send![alloc, initWithFrame: zero, configuration: config];
        let _: () = msg_send![&*popup, setNavigationDelegate: delegate()];
        let _: () = msg_send![&*popup, setUIDelegate: delegate()];
        let _: () = msg_send![&*popup, setHidden: true];
        let parent: *mut AnyObject = msg_send![webview, superview];
        if !parent.is_null() {
            let _: () = msg_send![parent, addSubview: &*popup];
        }
        let raw = Retained::into_raw(popup);
        let addr = raw as usize;
        POPUPS.lock().unwrap().push(addr);
        let app = APP.lock().unwrap().clone();
        if let Some(app) = app {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(6));
                let _ = app.run_on_main_thread(move || {
                    let mut p = POPUPS.lock().unwrap();
                    if let Some(i) = p.iter().position(|&v| v == addr) {
                        p.remove(i);
                        unsafe {
                            let popup = addr as *mut AnyObject;
                            let _: () = msg_send![popup, removeFromSuperview];
                            let _: () = msg_send![popup, release];
                        }
                    }
                });
            });
        }
        raw
    }
}

/// Put the console between the toolbar and the status bar of the main page.
unsafe fn place_view(main: *mut AnyObject, view: *mut AnyObject, top: f64, status: f64) {
    unsafe {
        let frame: Rc = msg_send![main, frame];
        let scroll: *mut AnyObject = msg_send![main, scrollView];
        let ins: Ins = msg_send![scroll, adjustedContentInset];
        let y = frame.o.y + ins.top + top;
        let h = (frame.s.h - ins.top - ins.bottom - top - status).max(100.0);
        let rect = Rc { o: Pt { x: frame.o.x, y }, s: Sz { w: frame.s.w, h } };
        let _: () = msg_send![view, setFrame: rect];
        if debug_on() {
            eprintln!(
                "[bobcat] layout: main view {}x{} at y {}, inset top {} bottom {}, toolbar {top}, status bar {status}, console {}x{h} at y {y}",
                frame.s.w, frame.s.h, frame.o.y, ins.top, ins.bottom, frame.s.w
            );
        }
    }
}

/// Build the console view, give it the session cookie and load the console page.
pub fn open(app: &AppHandle, ip: &str, console: &Console, script: &str) -> Result<(), String> {
    close(app);
    *APP.lock().unwrap() = Some(app.clone());
    *HOST.lock().unwrap() = ip.to_string();
    let (bar, total) = layout_heights();
    let total = total.max(bar + crate::html5::reserve() as f64);
    // the vendor's page script, then touch and the soft keyboard (ios_console_input.js)
    let (script, url) = (format!("{script}\n{INPUT_JS}"), console.url.clone());
    let cookie = console.session.cookie.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or("bad cookie")?;
    let domain = console.web_host.clone();
    on_main(app, move |main| unsafe {
        let config: Retained<AnyObject> = msg_send![msg_send![class!(WKWebViewConfiguration), alloc], init];
        // the viewer opens its certificate window by itself when it loads
        let prefs: *mut AnyObject = msg_send![&*config, preferences];
        let _: () = msg_send![prefs, setJavaScriptCanOpenWindowsAutomatically: true];
        // the consoles are desktop pages (WKContentModeDesktop = 2)
        let pagepref: *mut AnyObject = msg_send![&*config, defaultWebpagePreferences];
        let _: () = msg_send![pagepref, setPreferredContentMode: 2isize];
        // run the page script before the page's own (injection time 0 = document start), in every frame
        let ucc: *mut AnyObject = msg_send![&*config, userContentController];
        let user_script: Retained<AnyObject> = msg_send![
            msg_send![class!(WKUserScript), alloc],
            initWithSource: &*ns(&script), injectionTime: 0isize, forMainFrameOnly: false
        ];
        let _: () = msg_send![ucc, addUserScript: &*user_script];

        let alloc: Allocated<AnyObject> = msg_send![class!(WKWebView), alloc];
        let zero = Rc { o: Pt { x: 0.0, y: 0.0 }, s: Sz { w: 100.0, h: 100.0 } };
        let view: Retained<AnyObject> = msg_send![alloc, initWithFrame: zero, configuration: &*config];
        let d = delegate();
        let _: () = msg_send![&*view, setNavigationDelegate: d];
        let _: () = msg_send![&*view, setUIDelegate: d];
        if debug_on() {
            // lets Safari's Develop menu inspect the console page
            let _: () = msg_send![&*view, setInspectable: true];
        }
        let parent: *mut AnyObject = msg_send![main, superview];
        if parent.is_null() {
            return Err("the main web view has no parent view".to_string());
        }
        let _: () = msg_send![parent, addSubview: &*view];
        place_view(main, &*view as *const AnyObject as *mut AnyObject, bar, (total - bar).max(0.0));

        // the session cookie first, then the page (the cookie store answers asynchronously)
        let props: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), dictionary];
        for (k, v) in [("Name", cookie.0.as_str()), ("Value", cookie.1.as_str()), ("Domain", domain.as_str()), ("Path", "/"), ("Secure", "TRUE")] {
            let _: () = msg_send![&*props, setObject: &*ns(v), forKey: &*ns(k)];
        }
        let http_cookie: *mut AnyObject = msg_send![class!(NSHTTPCookie), cookieWithProperties: &*props];
        if http_cookie.is_null() {
            return Err("could not make the session cookie".to_string());
        }
        let raw = Retained::into_raw(view);
        *CONSOLE.lock().unwrap() = raw as usize;
        let load_url = url.clone();
        let load = block2::RcBlock::new(move || {
            let nsurl: *mut AnyObject = msg_send![class!(NSURL), URLWithString: &*ns(&load_url)];
            let request: *mut AnyObject = msg_send![class!(NSURLRequest), requestWithURL: nsurl];
            let _: *mut AnyObject = msg_send![raw, loadRequest: request];
        });
        let data_store: *mut AnyObject = msg_send![&*config, websiteDataStore];
        let store: *mut AnyObject = msg_send![data_store, httpCookieStore];
        let _: () = msg_send![store, setCookie: http_cookie, completionHandler: &*load];
        Ok(())
    })?
}

/// Move the console when the page reports a new toolbar/status bar height or the window changes.
pub fn place(app: &AppHandle, bar: f64, status: f64) {
    let _ = on_main(app, move |main| unsafe {
        let view = *CONSOLE.lock().unwrap();
        if view != 0 {
            place_view(main, view as *mut AnyObject, bar, status);
        }
    });
}

/// Run JavaScript in the console page (no result).
pub fn eval(app: &AppHandle, js: String) -> Result<(), String> {
    on_main(app, move |_| unsafe {
        let view = *CONSOLE.lock().unwrap();
        if view == 0 {
            return Err("the HTML5 console is not open".to_string());
        }
        let nil: *mut AnyObject = std::ptr::null_mut();
        let _: () = msg_send![view as *mut AnyObject, evaluateJavaScript: &*ns(&js), completionHandler: nil];
        Ok(())
    })?
}

/// The page zoom (WKWebView.pageZoom, iOS 14 and later).
pub fn zoom(app: &AppHandle, factor: f64) -> Result<(), String> {
    on_main(app, move |_| unsafe {
        let view = *CONSOLE.lock().unwrap();
        if view == 0 {
            return Err("the HTML5 console is not open".to_string());
        }
        let _: () = msg_send![view as *mut AnyObject, setPageZoom: factor];
        Ok(())
    })?
}

pub fn is_open() -> bool {
    *CONSOLE.lock().unwrap() != 0
}

/// Remove the console view and any pop-ups.
pub fn close(app: &AppHandle) {
    if !is_open() && POPUPS.lock().unwrap().is_empty() {
        return;
    }
    let _ = on_main(app, |_| unsafe {
        let mut view = CONSOLE.lock().unwrap();
        if *view != 0 {
            let v = *view as *mut AnyObject;
            let _: () = msg_send![v, stopLoading];
            let _: () = msg_send![v, removeFromSuperview];
            let _: () = msg_send![v, release];
            *view = 0;
        }
        for p in POPUPS.lock().unwrap().drain(..) {
            let _: () = msg_send![p as *mut AnyObject, removeFromSuperview];
            let _: () = msg_send![p as *mut AnyObject, release];
        }
    });
}
