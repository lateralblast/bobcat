// bobcat-cli - iDRAC management command line tool
// Version: 2.3.0
// License: CC BY-NC-SA 4.0 (see LICENSE.md)

use std::io::{Read, Write};
use std::thread;
use std::net::TcpStream;
use std::process::ExitCode;
use std::time::Duration;

mod amt;
mod amt_ider;
mod amt_redir;
mod keychain;
mod screen_text;
mod vnc_text;
#[cfg(unix)]
mod serial;
#[cfg(unix)]
mod usb_font;
#[cfg(unix)]
mod usb_kvm;
#[cfg(unix)]
mod usb_kvm_codec;

use clap::{Parser, ValueEnum};
use ssh2::Session;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Feature {
    /// The iDRAC VNC server (TCP 5901)
    Vnc,
    /// The iDRAC HTML5 virtual console (browser, HTTPS)
    Html5,
    /// The iDRAC Java virtual console (Java Web Start viewer)
    Java,
    /// IPMI over LAN, Serial over LAN and serial console redirection (with --amt: AMT's Serial over LAN)
    Sol,
    /// With --amt only: IDE-R virtual media (CD/DVD and floppy images served from this computer)
    Ider,
}

/// What `--disconnect` ends on the iDRAC
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Disconnect {
    /// Show the iDRAC's sessions (racadm getssninfo) and end nothing
    List,
    /// Virtual media: the mapped ISO/image of a console session (HTML5/Java), a remote image, and
    /// any Virtual Media session
    #[value(alias = "iso", alias = "vm", alias = "virtualmedia")]
    Media,
    /// Web interface (GUI) sessions
    Gui,
    /// Virtual Console sessions (HTML5, Java)
    #[value(alias = "console", alias = "virtualconsole")]
    Vc,
    /// SSH sessions (the one this runs in cannot be closed and is left)
    Ssh,
    /// Serial console sessions (listed as SOL: ipmitool Serial over LAN and the SSH `console com2` console)
    Sol,
    /// Every other iDRAC session of any type with `racadm closessn -a`
    Sessions,
    /// Virtual media first, then all sessions
    All,
}

impl Disconnect {
    /// The session type as `racadm getssninfo` names it, for the types that close by session ID.
    fn session_type(self) -> Option<&'static str> {
        match self {
            Disconnect::Gui => Some("GUI"),
            Disconnect::Vc => Some("Virtual Console"),
            Disconnect::Ssh => Some("SSH"),
            Disconnect::Sol => Some("SOL"),
            _ => None,
        }
    }
}

/// Power actions for an Intel AMT device (`--amt --power`)
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Power {
    /// Show the power state
    Status,
    /// Power on
    On,
    /// Soft power off
    Off,
    /// Hard power off
    OffHard,
    /// Power cycle
    Cycle,
    /// Reset
    Reset,
    /// Sleep (deep)
    Sleep,
    /// Hibernate
    Hibernate,
    /// Send a non-maskable interrupt (diagnostic)
    Nmi,
}

impl Power {
    /// The iLO CLI command for the action (the iLO's POWER verb: ON, OFF = press, HOLD = press and
    /// hold, RESET; NMI has its own verb).
    fn ilo_command(self) -> Option<&'static str> {
        match self {
            Power::Status => Some("POWER"),
            Power::On => Some("POWER ON"),
            Power::Off => Some("POWER OFF"),
            Power::OffHard => Some("POWER HOLD"),
            Power::Reset => Some("POWER RESET"),
            Power::Nmi => Some("NMI"),
            Power::Cycle | Power::Sleep | Power::Hibernate => None,
        }
    }

    /// AMT's CIM_PowerManagementService number for the action.
    fn amt_state(self) -> Option<u32> {
        match self {
            Power::Status => None,
            Power::On => Some(2),
            Power::Sleep => Some(4),
            Power::Cycle => Some(5),
            Power::OffHard => Some(6),
            Power::Hibernate => Some(7),
            Power::Off => Some(8),
            Power::Reset => Some(10),
            Power::Nmi => Some(11),
        }
    }
}

/// What the next start of an Intel AMT machine should do (`--amt --boot`)
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Boot {
    /// Show the device's boot settings
    Status,
    /// Boot from the hard drive
    Hdd,
    /// Boot from the network (PXE)
    Pxe,
    /// Boot from a CD/DVD (or an IDER image)
    Cd,
    /// Boot the diagnostic partition
    Diag,
    /// Enter the BIOS setup
    Bios,
    /// Clear any boot override
    Normal,
    /// Boot from the IDE-R virtual CD/DVD (start the image with --ider-cd)
    IderCd,
    /// Boot from the IDE-R virtual floppy (start the image with --ider-floppy)
    IderFloppy,
}

impl Boot {
    fn source(self) -> Option<amt::BootSource> {
        match self {
            Boot::Status => None,
            Boot::Hdd => Some(amt::BootSource::Hdd),
            Boot::Pxe => Some(amt::BootSource::Pxe),
            Boot::Cd => Some(amt::BootSource::Cd),
            Boot::Diag => Some(amt::BootSource::Diag),
            Boot::Bios => Some(amt::BootSource::Bios),
            Boot::Normal => Some(amt::BootSource::Normal),
            Boot::IderCd => Some(amt::BootSource::IderCd),
            Boot::IderFloppy => Some(amt::BootSource::IderFloppy),
        }
    }
}

/// When the AMT machine starts using the IDE-R image
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum IderStartArg {
    /// At the next boot
    Reboot,
    /// After the OS has shut down gracefully
    Graceful,
    /// Immediately
    Now,
}

/// iDRAC VNC SSL encryption setting (iDRAC.VNCServer.SSLEncryptionBitLength)
#[derive(Clone, Copy, ValueEnum)]
enum SslEbl {
    #[value(name = "Disabled")]
    Disabled,
    #[value(name = "Auto_Negotiate")]
    AutoNegotiate,
    #[value(name = "128-Bit_or_higher")]
    Bit128,
    #[value(name = "168-Bit_or_higher")]
    Bit168,
}

impl SslEbl {
    fn racadm(self) -> &'static str {
        match self {
            // racadm only accepts the numeric values (names are rejected)
            SslEbl::Disabled => "0",
            SslEbl::AutoNegotiate => "1",
            SslEbl::Bit128 => "2",
            SslEbl::Bit168 => "3",
        }
    }
}

/// Serial parity (--console serial)
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Parity {
    /// no parity bit
    None,
    /// even parity
    Even,
    /// odd parity
    Odd,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Console {
    /// Serial over LAN via ipmitool (escape: ~.)
    Sol,
    /// The iDRAC's SSH `console com2` (escape: ~. or Ctrl+\)
    Ssh,
    /// The VNC console converted to text (escape: ~.)
    Vnc,
    /// The "Analog VGA+KM to USB Adapter": the server's screen as text, typed keys sent (escape: Ctrl+\; no --ip or login)
    Usb,
    /// A serial console on a USB serial adaptor (raw 8N1 at --baud; escape: Ctrl+\; no --ip or login)
    Serial,
}

#[derive(Parser)]
#[command(name = "bobcat-cli", version, about = "iDRAC management command line tool")]
struct Args {
    /// Check that required external packages are installed, then exit
    #[arg(long)]
    check: bool,

    /// With --check, install any missing packages (apt-get with sudo on Linux, Homebrew on macOS; also Rosetta 2 on Apple Silicon)
    #[arg(long, requires = "check")]
    install: bool,

    /// IP address of the iDRAC (not needed with --console usb or serial)
    #[arg(long, required_unless_present_any = ["check", "console"], default_value = "")]
    ip: String,

    /// iDRAC username (not needed with --console usb or serial)
    #[arg(long, required_unless_present_any = ["check", "console"], default_value = "")]
    user: String,

    /// With --console serial: the serial device (default: the only USB serial adaptor found, e.g. /dev/cu.usbserial-*)
    #[arg(long, value_name = "DEVICE")]
    serial_port: Option<String>,

    /// With --console serial: the speed (9600, 19200, 38400, 57600 or 115200)
    #[arg(long, default_value_t = 9600)]
    baud: u32,

    /// With --console serial: data bits (5 to 8)
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u8).range(5..=8))]
    data_bits: u8,

    /// With --console serial: parity
    #[arg(long, value_enum, default_value = "none")]
    parity: Parity,

    /// With --console serial: stop bits (1 or 2); no flow control
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=2))]
    stop_bits: u8,

    /// iDRAC password, or with --amt the AMT admin password (prefer the BOBCAT_PASS environment
    /// variable or the interactive prompt: command-line arguments are visible in `ps`)
    #[arg(long = "pass", env = "BOBCAT_PASS", hide_env_values = true)]
    pass: Option<String>,

    /// After success, save the iDRAC login password (sol, ssh, --enable/--disable) and the VNC
    /// password (--console vnc) in the OS keychain; they are used automatically next time
    #[arg(long)]
    save: bool,

    /// Remove the saved keychain passwords (login for --user, and VNC) for --ip, then exit
    #[arg(long)]
    forget: bool,

    /// VNC password to set with --enable vnc, or with --amt the AMT KVM's RFB password (exactly 8
    /// characters: upper, lower, digit, special); visible in `ps`, so prefer the BOBCAT_VNC_PASS
    /// environment variable or the interactive prompt
    #[arg(long, env = "BOBCAT_VNC_PASS", hide_env_values = true)]
    vncpass: Option<String>,

    /// VNC server port (set with --enable vnc, used by --console vnc)
    #[arg(long, default_value_t = 5901, value_parser = clap::value_parser!(u16).range(1024..))]
    port: u16,

    /// VNC SSL encryption bit length (set with --enable vnc)
    #[arg(long, value_enum, default_value = "Disabled")]
    sslebl: SslEbl,

    /// VNC idle timeout in seconds (set with --enable vnc)
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(60..=10800))]
    timeout: u32,

    /// Accept a changed SSH host key or TLS certificate and save it (use only if you expected the change)
    #[arg(long)]
    trust_new_hostkey: bool,

    /// Use TLS for --console vnc (the default; needs VNC SSL encryption enabled on the iDRAC)
    #[arg(long, conflicts_with = "notls")]
    tls: bool,

    /// Do not use TLS for --console vnc (plain VNC)
    #[arg(long)]
    notls: bool,

    /// With --console vnc, forget the saved character table for this iDRAC and learn it again
    #[arg(long)]
    relearn: bool,

    /// Manage an Intel AMT (vPro) device instead of an iDRAC: --ip is the AMT address and --user
    /// its admin user (usually admin). With --amt: --info, --power, --enable vnc / --disable vnc
    /// (the AMT KVM, an RFB server on 5900), --console vnc (port 5900, no TLS) and --console sol (Serial over LAN on 16994, no ipmitool) work
    #[arg(long)]
    amt: bool,

    /// With --amt, the AMT web-services port (default 16992, or 16993 with TLS). With TLS the
    /// redirection port is 16995 (SOL, KVM). TLS is used when the device answers on 16993; --tls and
    /// --notls force the choice. The device's certificate is pinned like an iDRAC's (--trust-new-hostkey
    /// accepts a changed one)
    #[arg(long)]
    amt_port: Option<u16>,

    /// With --amt, show what the device reports (firmware, power, provisioning, KVM, redirection)
    #[arg(long, requires = "amt")]
    info: bool,

    /// Show or change the power state (an Intel AMT device with --amt, or an HPE iLO; on an iLO:
    /// status, on, off, off-hard, reset and nmi)
    #[arg(long, value_enum)]
    power: Option<Power>,

    /// With --amt, try several shapes of the KVM settings Put and print the device's answer to each
    /// (changes the RFB password; for finding what a firmware accepts)
    #[arg(long, requires = "amt", hide = true)]
    amt_diagnose_kvm: bool,

    /// With --amt, open an AMT redirection session (SOL, IDER or KVMR) on port 16994, authenticate and
    /// show what the device sends next (for checking the redirection protocol)
    #[arg(long, requires = "amt", hide = true, value_name = "SOL|IDER|KVMR|BRIDGE")]
    amt_redir_test: Option<String>,

    /// With --amt, choose what the NEXT start does: boot once from hdd, pxe, cd or diag, enter the
    /// BIOS setup (bios), clear the override (normal) or show the boot settings (status). It does not
    /// power anything: combine it with --power on (machine off) or --power reset / cycle
    #[arg(long, value_enum, requires = "amt")]
    boot: Option<Boot>,

    /// With --amt, serve this CD/DVD image (.iso) to the machine as a virtual CD/DVD drive (IDE-R). The
    /// session stays open until Ctrl+C: start it first, then boot from it (--boot ider-cd --power reset)
    #[arg(long, requires = "amt", value_name = "FILE")]
    ider_cd: Option<std::path::PathBuf>,

    /// With --amt, serve this floppy image (.img) as a virtual floppy drive (IDE-R), like --ider-cd
    #[arg(long, requires = "amt", value_name = "FILE")]
    ider_floppy: Option<std::path::PathBuf>,

    /// With --ider-cd / --ider-floppy: when the machine starts using the image: reboot (the next
    /// boot, the default), graceful or now
    #[arg(long, value_enum, default_value = "reboot")]
    ider_start: IderStartArg,

    /// With --ider-cd / --ider-floppy: also make the NEXT start boot from that image (the CD if both are
    /// given), the same as --boot ider-cd / ider-floppy. Add --power on / reset / cycle to start it now
    #[arg(long, conflicts_with = "boot")]
    ider_boot: bool,

    /// With --boot, redirect the BIOS / boot text to Serial over LAN (then use --console sol)
    #[arg(long, requires = "boot")]
    boot_sol: bool,

    /// Do not ask before a power change
    #[arg(long, requires = "power")]
    yes: bool,

    /// Open a text console to the server (sol needs ipmitool)
    #[arg(long, value_enum)]
    console: Option<Console>,

    /// Enable iDRAC features via racadm over SSH
    #[arg(long, value_enum, value_delimiter = ',')]
    enable: Vec<Feature>,

    /// Disable iDRAC features via racadm over SSH
    #[arg(long, value_enum, value_delimiter = ',')]
    disable: Vec<Feature>,

    /// End sessions on the iDRAC via racadm over SSH: list shows them, media (alias iso, vm)
    /// disconnects virtual media (e.g. after a console was closed with an image still mapped), gui,
    /// vc (virtual console), ssh and sol close the sessions of that type, sessions closes all other
    /// sessions, all does media and sessions
    #[arg(long, value_enum, value_delimiter = ',')]
    disconnect: Vec<Disconnect>,
}

/// Run one command on the iDRAC over SSH. Credentials are handed to the SSH
/// library in-process, so they never appear in any process argument list.
fn run(sess: &Session, cmd: &str) -> Result<String, String> {
    let mut ch = sess.channel_session().map_err(|e| e.to_string())?;
    ch.exec(cmd).map_err(|e| e.to_string())?;
    let mut out = String::new();
    ch.read_to_string(&mut out).map_err(|e| e.to_string())?;
    ch.wait_close().map_err(|e| e.to_string())?;
    // racadm over SSH exits 0 even when it fails, so look for its error text
    if out.contains("ERROR") {
        return Err(format!("`{cmd}` failed: {}", out.trim()));
    }
    match ch.exit_status().map_err(|e| e.to_string())? {
        0 => Ok(out),
        n => Err(format!("`{cmd}` exited with {n}: {}", out.trim())),
    }
}

/// Saved SSH host key fingerprints and TLS certificate pins. Shared with bobcat: same file,
/// SSH keys are "ssh:<ip>".
fn pins_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    base.join("bobcat").join("known_certs.json")
}

/// Where dracon-gui (the old name of the GUI) kept the pins; still read if the new file is missing.
fn legacy_pins_path() -> std::path::PathBuf {
    let mut p = pins_path();
    p.pop();
    p.pop();
    p.join("dracon-gui").join("known_certs.json")
}

fn load_pins() -> std::collections::HashMap<String, String> {
    // first run under the new name: copy the old file across, then use the new one
    if !pins_path().exists() && legacy_pins_path().exists() {
        if let Some(dir) = pins_path().parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::copy(legacy_pins_path(), pins_path());
    }
    let path = if pins_path().exists() { pins_path() } else { legacy_pins_path() };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_pin(key: &str, fp: &str) -> Result<(), String> {
    let mut pins = load_pins();
    pins.insert(key.to_string(), fp.to_string());
    let path = pins_path();
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&path, serde_json::to_string_pretty(&pins).unwrap()).map_err(|e| e.to_string())
}

/// Trust on first use for the SSH host key. Runs before any password is sent.
fn check_hostkey(ip: &str, sess: &Session, trust_new: bool) -> Result<(), String> {
    let fp = sess
        .host_key_hash(ssh2::HashType::Sha256)
        .ok_or("the iDRAC presented no SSH host key")?
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let key = format!("ssh:{ip}");
    match load_pins().get(&key) {
        None => {
            save_pin(&key, &fp)?;
            eprintln!("Saved SSH host key for {ip} (SHA-256 {fp})");
            Ok(())
        }
        Some(p) if *p == fp => Ok(()),
        Some(_) if trust_new => {
            save_pin(&key, &fp)?;
            eprintln!("Replaced the saved SSH host key for {ip} (SHA-256 {fp})");
            Ok(())
        }
        Some(p) => Err(format!(
            "WARNING: the SSH host key for {ip} has changed since it was first saved; connection blocked.\n  saved: {p}\n  now:   {fp}\nIf you expected this, run again with --trust-new-hostkey."
        )),
    }
}

fn connect(ip: &str, user: &str, pass: &str, trust_new: bool) -> Result<Session, String> {
    let tcp = TcpStream::connect_timeout(
        &format!("{ip}:22").parse().map_err(|e| format!("bad ip: {e}"))?,
        Duration::from_secs(10),
    )
    .map_err(|e| format!("connect failed: {e}"))?;
    let mut sess = Session::new().map_err(|e| e.to_string())?;
    sess.set_tcp_stream(tcp);
    sess.handshake().map_err(|e| format!("ssh handshake: {e}"))?;
    check_hostkey(ip, &sess, trust_new)?;
    sess.userauth_password(user, pass)
        .map_err(|e| format!("authentication failed: {e}"))?;
    Ok(sess)
}

fn enable_vnc(sess: &Session, vncpass: Option<&str>, port: u16, sslebl: SslEbl, timeout: u32) -> Result<(), String> {
    let pw = match vncpass {
        Some(p) => p.to_string(),
        None => rpassword::prompt_password("New VNC password (max 8 chars): ")
            .map_err(|e| e.to_string())?,
    };
    if pw.is_empty() || pw.len() > 8 || !pw.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("VNC password must be 1-8 alphanumeric characters".into());
    }
    run(sess, &format!("racadm set iDRAC.VNCServer.Password {pw}"))?;
    run(sess, &format!("racadm set iDRAC.VNCServer.Port {port}"))?;
    run(
        sess,
        &format!("racadm set iDRAC.VNCServer.SSLEncryptionBitLength {}", sslebl.racadm()),
    )?;
    run(sess, &format!("racadm set iDRAC.VNCServer.Timeout {timeout}"))?;
    run(sess, "racadm set iDRAC.VNCServer.Enable Enabled")?;
    let state = run(sess, "racadm get iDRAC.VNCServer")?;
    println!("{}", state.trim());
    Ok(())
}

/// Enable the virtual console and select a viewer plugin
/// (PluginType: 1 = Java, 2 = HTML5; 0 is ActiveX).
fn enable_console(sess: &Session, plugin_type: u8) -> Result<(), String> {
    run(sess, "racadm set iDRAC.VirtualConsole.Enable Enabled")?;
    run(sess, &format!("racadm set iDRAC.VirtualConsole.PluginType {plugin_type}"))?;
    let state = run(sess, "racadm get iDRAC.VirtualConsole")?;
    println!("{}", state.trim());
    Ok(())
}

/// Current value of a racadm attribute, e.g. `iDRAC.IPMISOL.BaudRate` -> "115200".
fn get_attr(sess: &Session, attr: &str) -> Result<String, String> {
    let key = attr.rsplit('.').next().unwrap();
    let out = run(sess, &format!("racadm get {attr}"))?;
    out.lines()
        .find_map(|l| l.trim().strip_prefix(&format!("{key}=")).map(|v| v.trim().to_string()))
        .ok_or_else(|| format!("could not read {attr}"))
}

/// Set `attr` to `value` unless it already shows `value`. Returns true if it changed.
fn ensure(sess: &Session, attr: &str, value: &str) -> Result<bool, String> {
    if get_attr(sess, attr)? == value {
        println!("[ok]      {attr} = {value}");
        return Ok(false);
    }
    run(sess, &format!("racadm set {attr} {value}"))?;
    println!("[changed] {attr} = {value}");
    Ok(true)
}

/// Enable IPMI over LAN, Serial over LAN and serial console redirection.
/// iDRAC settings apply immediately. BIOS serial redirection is only staged
/// (a job that runs at the next reboot): the server is never rebooted here.
fn enable_sol(sess: &Session) -> Result<(), String> {
    ensure(sess, "iDRAC.IPMILan.Enable", "Enabled")?;
    ensure(sess, "iDRAC.IPMISOL.Enable", "Enabled")?;
    ensure(sess, "iDRAC.IPMISOL.BaudRate", "115200")?;
    ensure(sess, "iDRAC.IPMISOL.MinPrivilege", "4")?; // 4 = Administrator
    ensure(sess, "iDRAC.Serial.Enable", "Enabled")?;
    ensure(sess, "iDRAC.SerialRedirection.Enable", "Enabled")?;

    // BIOS serial console redirection to COM2 (what SOL listens on) at 115200
    let mut bios = false;
    bios |= ensure(sess, "BIOS.SerialCommSettings.SerialComm", "OnConRedirCom2")?;
    bios |= ensure(sess, "BIOS.SerialCommSettings.SerialPortAddress", "Serial1Com2Serial2Com1")?;
    bios |= ensure(sess, "BIOS.SerialCommSettings.RedirAfterBoot", "Enabled")?;
    bios |= ensure(sess, "BIOS.SerialCommSettings.FailSafeBaud", "115200")?;
    if bios {
        let job = run(sess, "racadm jobqueue create BIOS.Setup.1-1")?;
        println!("{}", job.trim());
        println!("\nBIOS serial redirection is staged and applies at the next server reboot (not rebooted).");
    }
    println!("\nSOL: ipmitool -I lanplus -H <ip> -U <user> -E sol activate");
    println!("  or over SSH to the iDRAC: console com2");
    Ok(())
}

/// An iLO CLI (SMASH CLP) session over an SSH shell (an exec channel never ends on an iLO, so it
/// cannot be used for single commands). Each command's output is read up to the next prompt.
struct IloCli {
    ch: ssh2::Channel,
}

impl IloCli {
    fn open(sess: &Session) -> Result<IloCli, String> {
        let mut ch = sess.channel_session().map_err(|e| e.to_string())?;
        ch.request_pty("vt100", None, Some((200, 50, 0, 0))).map_err(|e| e.to_string())?;
        ch.shell().map_err(|e| e.to_string())?;
        sess.set_timeout(15000);
        let mut cli = IloCli { ch };
        cli.read_until_prompt(false)?; // the login banner
        Ok(cli)
    }

    fn read_until_prompt(&mut self, need_status: bool) -> Result<String, String> {
        let mut seen = String::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = self.ch.read(&mut buf).map_err(|e| format!("no answer from the iLO CLI ({e}); got: {}", seen.trim()))?;
            if n == 0 {
                return Err(format!("the iLO CLI closed the session; got: {}", seen.trim()));
            }
            seen.push_str(&String::from_utf8_lossy(&buf[..n]));
            let after = if need_status { seen.find("status=") } else { Some(0) };
            if after.is_some_and(|i| seen[i..].contains("hpiLO->")) {
                return Ok(seen);
            }
        }
    }

    /// Run one command; it reports `status=0` when it worked.
    fn run(&mut self, cmd: &str) -> Result<String, String> {
        self.ch.write_all(format!("{cmd}\r").as_bytes()).map_err(|e| e.to_string())?;
        let out = self.read_until_prompt(true)?;
        if out.contains("COMMAND PROCESSING FAILED") || !out.contains("status=0") {
            return Err(format!("iLO command `{cmd}` failed: {}", out.trim()));
        }
        Ok(out)
    }

    fn close(mut self) {
        let _ = self.ch.write_all(b"exit\r");
        let _ = self.ch.close();
    }
}

/// `--power` on an iLO: the iLO CLI's POWER verb over SSH.
fn ilo_power(args: &Args, pass: &str) -> Result<(), String> {
    let p = args.power.ok_or("no power action")?;
    if !is_ilo(&args.ip) {
        return Err("--power works with an Intel AMT device (--amt) or an HPE iLO; this BMC is not an iLO (BOBCAT_BMC=ilo forces it)".into());
    }
    let name = p.to_possible_value().map(|v| v.get_name().to_string()).unwrap_or_default();
    let cmd = p.ilo_command().ok_or_else(|| format!("--power {name} is not available on an iLO (status, on, off, off-hard, reset, nmi are)"))?;
    if !matches!(p, Power::Status | Power::On) && !args.yes {
        let ans = rpassword::prompt_password(format!("Really send power action `{name}` to {}? Type yes: ", args.ip)).map_err(|e| e.to_string())?;
        if ans.trim() != "yes" {
            return Err("stopped".into());
        }
    }
    let sess = connect(&args.ip, &args.user, pass, args.trust_new_hostkey)?;
    let mut cli = IloCli::open(&sess)?;
    let r = cli.run(cmd);
    cli.close();
    // the iLO's answer without the echoed command and the prompt
    let out = r?;
    let text: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("</>hpiLO->") && *l != cmd).collect();
    println!("{}", text.join("\n"));
    Ok(())
}

/// iLO: switch IPMI/DCMI over LAN (UDP 623, what `ipmitool ... sol activate` needs) on or off.
fn ilo_ipmi(cli: &mut IloCli, on: bool) -> Result<(), String> {
    let want = if on { "yes" } else { "no" };
    let prop = "oemhp_ipmi_dcmi_overlan_enable";
    let now = cli.run("show /map1/config1")?;
    if now.lines().any(|l| l.trim() == format!("{prop}={want}")) {
        println!("IPMI/DCMI over LAN is already {}.", if on { "enabled" } else { "disabled" });
    } else {
        cli.run(&format!("set /map1/config1 {prop}={want}"))?;
        let after = cli.run("show /map1/config1")?;
        if !after.lines().any(|l| l.trim() == format!("{prop}={want}")) {
            return Err(format!("the iLO did not take {prop}={want}"));
        }
        println!("IPMI/DCMI over LAN is now {}.", if on { "enabled" } else { "disabled" });
    }
    if on {
        println!("SOL: ipmitool -I lanplus -H <ip> -U <user> -E sol activate");
        println!("  or over SSH to the iLO: bobcat-cli --console ssh (runs `vsp`)");
        println!("The server's BIOS must send its console to the virtual serial port (RBSU > System Options > Serial Port Options, BIOS Serial Console & EMS); that is a host setting and is not changed here.");
    }
    Ok(())
}

fn disable_vnc(sess: &Session) -> Result<(), String> {
    run(sess, "racadm set iDRAC.VNCServer.Enable Disabled")?;
    let state = run(sess, "racadm get iDRAC.VNCServer")?;
    println!("{}", state.trim());
    Ok(())
}

enum Probe {
    /// Executable found in PATH (on macOS also in the Homebrew folders, which a GUI-launched
    /// or minimal PATH may leave out)
    Bin(&'static str),
    /// Shared library soname known to the dynamic linker (Linux only)
    #[cfg(target_os = "linux")]
    Lib(&'static str),
    /// Rosetta 2, which runs the Intel-only Java viewer on Apple Silicon
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Rosetta,
    /// A Java runtime for the GUI's Java console: BOBCAT_JAVA, the Java 8 the GUI downloaded into
    /// ~/.config/bobcat/java (macOS), or `java` from the PATH (elsewhere)
    Java,
}

struct Dep {
    name: &'static str,
    probe: Probe,
    /// Debian/Ubuntu package that provides it
    apt: &'static str,
    /// Fedora/RHEL (dnf) package
    dnf: &'static str,
    /// openSUSE (zypper) package
    zypper: &'static str,
    /// Homebrew formula (macOS)
    brew: &'static str,
    purpose: &'static str,
    /// Optional: shown, but a miss does not fail --check; `hint` says what to do about it
    optional: bool,
    hint: &'static str,
}

const DEPS: &[Dep] = &[
    Dep {
        name: "ipmitool",
        probe: Probe::Bin("ipmitool"),
        apt: "ipmitool",
        dnf: "ipmitool",
        zypper: "ipmitool",
        brew: "ipmitool",
        purpose: "--console sol",
        optional: false,
        hint: "",
    },
    Dep {
        name: "tesseract",
        probe: Probe::Bin("tesseract"),
        apt: "tesseract-ocr",
        dnf: "tesseract",
        zypper: "tesseract-ocr",
        brew: "tesseract",
        purpose: "--console vnc, GUI: Copy (OCR)",
        optional: false,
        hint: "",
    },
    #[cfg(target_os = "linux")]
    Dep {
        name: "WebKitGTK 4.1",
        probe: Probe::Lib("libwebkit2gtk-4.1.so.0"),
        apt: "libwebkit2gtk-4.1-0",
        dnf: "webkit2gtk4.1",
        zypper: "libwebkit2gtk-4_1-0",
        brew: "",
        purpose: "GUI: window rendering",
        optional: false,
        hint: "",
    },
    #[cfg(target_os = "linux")]
    Dep {
        name: "GTK 3",
        probe: Probe::Lib("libgtk-3.so.0"),
        apt: "libgtk-3-0",
        dnf: "gtk3",
        zypper: "libgtk-3-0",
        brew: "",
        purpose: "GUI: window toolkit",
        optional: false,
        hint: "",
    },
    #[cfg(target_os = "macos")]
    Dep {
        name: "Homebrew",
        probe: Probe::Bin("brew"),
        apt: "",
        dnf: "",
        zypper: "",
        brew: "",
        purpose: "needed only for --install",
        optional: true,
        hint: "install it from https://brew.sh",
    },
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Dep {
        name: "Rosetta 2",
        probe: Probe::Rosetta,
        apt: "",
        dnf: "",
        zypper: "",
        brew: "",
        purpose: "GUI: Java console (Intel-only viewer)",
        optional: true,
        hint: "softwareupdate --install-rosetta --agree-to-license (or --check --install)",
    },
    #[cfg(target_os = "linux")]
    Dep {
        name: "rpmbuild",
        probe: Probe::Bin("rpmbuild"),
        apt: "rpm",
        dnf: "rpm-build",
        zypper: "rpm-build",
        brew: "",
        purpose: "build.sh --package rpm",
        optional: true,
        hint: "sudo apt install rpm (Fedora/openSUSE: rpm-build), or --check --install",
    },
    Dep {
        name: "gh",
        probe: Probe::Bin("gh"),
        apt: "gh",
        dnf: "gh",
        zypper: "github-cli",
        brew: "gh",
        purpose: "build.sh --release (GitHub CLI; also needs gh auth login)",
        optional: true,
        hint: "install the GitHub CLI from https://cli.github.com (apt/dnf: gh, zypper: github-cli, brew: gh), or --check --install",
    },
    Dep {
        name: "Java runtime",
        probe: Probe::Java,
        apt: "",
        dnf: "",
        zypper: "",
        brew: "",
        purpose: "GUI: Java console",
        optional: true,
        hint: if cfg!(target_os = "macos") {
            "the GUI downloads Java 8 on first use (or set BOBCAT_JAVA)"
        } else {
            "install Java 8 or later (apt: default-jre, dnf: java-latest-openjdk, zypper: java-17-openjdk) or set BOBCAT_JAVA"
        },
    },
];

fn config_dir() -> std::path::PathBuf {
    pins_path().parent().map(|p| p.to_path_buf()).unwrap_or_default()
}

fn present(probe: &Probe) -> bool {
    match probe {
        Probe::Bin(b) => {
            let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
            if cfg!(target_os = "macos") {
                dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(std::path::PathBuf::from));
            }
            dirs.iter().any(|d| d.join(b).is_file())
        }
        #[cfg(target_os = "linux")]
        // ldconfig is in /sbin, which a normal user's PATH lacks on Fedora and openSUSE
        Probe::Lib(l) => ["ldconfig", "/sbin/ldconfig", "/usr/sbin/ldconfig"].iter().any(|ld| {
            std::process::Command::new(ld)
                .arg("-p")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains(l))
                .unwrap_or(false)
        }),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        Probe::Rosetta => std::path::Path::new("/Library/Apple/usr/share/rosetta/rosetta").exists(),
        Probe::Java => {
            if let Some(p) = std::env::var_os("BOBCAT_JAVA") {
                return std::path::Path::new(&p).exists();
            }
            if cfg!(target_os = "macos") {
                std::fs::read_dir(config_dir().join("java"))
                    .map(|d| d.flatten().any(|e| e.path().join("Contents/Home/bin/java").exists()))
                    .unwrap_or(false)
            } else {
                present(&Probe::Bin("java"))
            }
        }
    }
}

fn check(install: bool) -> bool {
    let (mut missing, optional, extra) = report();
    // optional items that a package provides are installed too, when asked to
    if install {
        missing.extend(extra);
    }
    // Rosetta 2 is the one optional item bobcat-cli can install (it is not a package manager package)
    let rosetta = optional.contains(&"Rosetta 2");
    if missing.is_empty() && !(install && rosetta) {
        return true;
    }
    if !install {
        if !missing.is_empty() {
            println!("\nInstall with: {} {}", installer().0, missing.join(" "));
        }
        return missing.is_empty();
    }
    if !missing.is_empty() {
        println!("\nInstalling: {}", missing.join(" "));
        if let Err(e) = apt_install(&missing) {
            eprintln!("error: {e}");
            return false;
        }
    }
    if rosetta {
        println!("\nInstalling Rosetta 2 (softwareupdate may ask for your password)");
        let st = std::process::Command::new("softwareupdate").args(["--install-rosetta", "--agree-to-license"]).status();
        if !st.is_ok_and(|s| s.success()) {
            eprintln!("error: could not install Rosetta 2");
        }
    }
    println!();
    report().0.is_empty()
}

/// Print the status of every dependency; returns the packages that are missing (required), the
/// names of the missing optional ones and the packages that would provide those.
fn report() -> (Vec<&'static str>, Vec<&'static str>, Vec<&'static str>) {
    let mut missing = Vec::new();
    let mut optional = Vec::new();
    let mut extra = Vec::new();
    for d in DEPS {
        let ok = present(&d.probe);
        let tag = if ok { "ok" } else if d.optional { "--" } else { "MISSING" };
        println!("[{tag}] {} ({}){}", d.name, d.purpose, if !ok && d.optional { format!(": {}", d.hint) } else { String::new() });
        if !ok {
            if d.optional {
                optional.push(d.name);
                let pkg = pkg_name(d);
                if !pkg.is_empty() {
                    extra.push(pkg);
                }
            } else {
                missing.push(pkg_name(d));
            }
        }
    }
    (missing, optional, extra)
}

#[derive(Clone, Copy, PartialEq)]
enum PkgMgr {
    Apt,
    Dnf,
    Zypper,
    Brew,
}

/// The platform's package manager: Homebrew on macOS; on Linux from `ID`/`ID_LIKE` in /etc/os-release
/// (Debian-like: apt, Fedora/RHEL-like: dnf, openSUSE-like: zypper), else whichever is installed.
fn pkg_mgr() -> PkgMgr {
    if cfg!(target_os = "macos") {
        return PkgMgr::Brew;
    }
    let ids = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("ID=") || l.starts_with("ID_LIKE="))
        .flat_map(|l| l.split_once('=').map(|(_, v)| v.trim_matches('"').to_string()))
        .flat_map(|v| v.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    pkg_mgr_from(&ids, |b| present(&Probe::Bin(b)))
}

fn pkg_mgr_from(ids: &[String], have: impl Fn(&'static str) -> bool) -> PkgMgr {
    for id in ids {
        match id.as_str() {
            "debian" | "ubuntu" => return PkgMgr::Apt,
            "fedora" | "rhel" | "centos" => return PkgMgr::Dnf,
            "suse" | "opensuse" | "sles" => return PkgMgr::Zypper,
            _ => {}
        }
    }
    if have("apt-get") {
        PkgMgr::Apt
    } else if have("dnf") {
        PkgMgr::Dnf
    } else if have("zypper") {
        PkgMgr::Zypper
    } else {
        PkgMgr::Apt
    }
}

fn pkg_name(d: &Dep) -> &'static str {
    match pkg_mgr() {
        PkgMgr::Brew => d.brew,
        PkgMgr::Apt => d.apt,
        PkgMgr::Dnf => d.dnf,
        PkgMgr::Zypper => d.zypper,
    }
}

/// Package manager install command for this platform, as (display, program, args).
fn installer() -> (&'static str, &'static str, &'static [&'static str]) {
    match pkg_mgr() {
        PkgMgr::Brew => ("brew install", "brew", &["install"]),
        PkgMgr::Apt => ("sudo apt install", "apt-get", &["install", "-y"]),
        PkgMgr::Dnf => ("sudo dnf install", "dnf", &["install", "-y"]),
        PkgMgr::Zypper => ("sudo zypper install", "zypper", &["--non-interactive", "install"]),
    }
}

/// Install packages with the platform package manager (apt-get, dnf, zypper or brew). sudo (if needed) prompts on the terminal
/// itself, so bobcat-cli never sees the sudo password.
fn apt_install(pkgs: &[&str]) -> Result<(), String> {
    use std::process::Command;
    let (shown, prog, args) = installer();
    if !present(&Probe::Bin(prog)) {
        return Err(format!("{prog} not found; install manually: {shown} {}", pkgs.join(" ")));
    }
    let root = Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false);
    let mut cmd = if root || cfg!(target_os = "macos") {
        Command::new(prog)
    } else {
        let mut c = Command::new("sudo");
        c.arg(prog);
        c
    };
    let status = cmd
        .args(args)
        .args(pkgs)
        .status()
        .map_err(|e| format!("failed to run installer: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("installer exited with {status}"))
    }
}

/// Attach to the server's serial console over IPMI SOL by running
/// `ipmitool sol activate` on the terminal. The password reaches ipmitool
/// through its environment (-E), never on a command line.
fn console_sol(ip: &str, user: &str, pass: &str) -> Result<(), String> {
    use std::process::Command;
    if !present(&Probe::Bin("ipmitool")) {
        return Err(format!("ipmitool not found (install it with `{} ipmitool`, or bobcat-cli --check --install)", installer().0));
    }
    install_signal_handlers();
    eprintln!("Connecting to the serial console of {ip}. Press ~. to disconnect, ~? for help.");
    let mut child = Command::new("ipmitool")
        .args(["-I", "lanplus", "-H", ip, "-U", user, "-E", "sol", "activate"])
        .env("IPMI_PASSWORD", pass)
        .spawn()
        .map_err(|e| format!("failed to run ipmitool: {e}"))?;
    // ipmitool deactivates the SOL session itself when it exits normally (~.). If we
    // are told to stop (or the terminal closes and kills it), deactivate it for it.
    let deactivate = || {
        let _ = Command::new("ipmitool")
            .args(["-I", "lanplus", "-H", ip, "-U", user, "-E", "sol", "deactivate"])
            .env("IPMI_PASSWORD", pass)
            .output();
    };
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => {
                if signaled() {
                    deactivate();
                    return Ok(());
                }
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "ipmitool exited with {status} (if a SOL session is already active, run: \
                         ipmitool -I lanplus -H {ip} -U {user} -E sol deactivate){}",
                        if is_ilo(ip) { format!("\n{ILO_IPMI_HINT}") } else { String::new() }
                    ))
                };
            }
            None if signaled() => {
                deactivate();
                let _ = child.kill();
                let _ = child.wait();
                eprintln!("\n[disconnected]");
                return Ok(());
            }
            None => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Set by SIGTERM/SIGHUP/SIGINT so a console can hang up cleanly instead of dying.
static SIGNALED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALED.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn install_signal_handlers() {
    // Windows has no SIGHUP (Ctrl+C is SIGINT there)
    #[cfg(unix)]
    let signals = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];
    #[cfg(not(unix))]
    let signals = [libc::SIGTERM, libc::SIGINT];
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe
    unsafe {
        for sig in signals {
            libc::signal(sig, on_signal as *const () as libc::sighandler_t);
        }
    }
}

fn signaled() -> bool {
    SIGNALED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Puts the terminal into raw mode and restores it when dropped.
#[cfg(unix)]
struct RawMode(libc::termios);

#[cfg(unix)]
impl RawMode {
    fn enter() -> Result<RawMode, String> {
        // SAFETY: plain libc termios calls on stdin with a zeroed, then filled, struct
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return Err("--console ssh needs an interactive terminal".into());
            }
            let orig = t;
            libc::cfmakeraw(&mut t);
            if libc::tcsetattr(0, libc::TCSANOW, &t) != 0 {
                return Err("could not set raw terminal mode".into());
            }
            Ok(RawMode(orig))
        }
    }
}

#[cfg(unix)]
impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: restores the attributes saved in enter()
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

#[cfg(unix)]
fn term_size() -> (u32, u32) {
    // SAFETY: TIOCGWINSZ fills a winsize struct
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut w) == 0 && w.ws_col > 0 && w.ws_row > 0 {
            (w.ws_col as u32, w.ws_row as u32)
        } else {
            (80, 24)
        }
    }
}

/// Is there input waiting on stdin (waits up to `timeout_ms`)? Unix only, like the console modes.
#[cfg(unix)]
fn stdin_ready(timeout_ms: i32) -> bool {
    let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd for the duration of the call
    let ready = unsafe { libc::poll(&mut fd, 1, timeout_ms) };
    ready > 0 && fd.revents & (libc::POLLIN | libc::POLLHUP) != 0
}

// The terminal consoles (--console vnc|sol|ssh) need a Unix terminal (termios, poll). On Windows
// they are refused up front (see run), and these stand-ins only keep the shared code compiling.
#[cfg(not(unix))]
struct RawMode;

#[cfg(not(unix))]
impl RawMode {
    fn enter() -> Result<RawMode, String> {
        Err(CONSOLE_NOT_ON_WINDOWS.into())
    }
}

#[cfg(not(unix))]
fn term_size() -> (u32, u32) {
    (80, 24)
}

#[cfg(not(unix))]
fn stdin_ready(_timeout_ms: i32) -> bool {
    false
}

#[cfg(not(unix))]
const CONSOLE_NOT_ON_WINDOWS: &str = "--console (vnc, sol, ssh) needs a Unix terminal and is not available on Windows; use the GUI (bobcat) for consoles";

/// End the console cleanly: send the iDRAC's quit key (Ctrl+\\) so it releases the
/// serial device, wait briefly, then close the channel and say goodbye.
fn ssh_goodbye(sess: &Session, ch: &mut ssh2::Channel, send_quit: bool) {
    sess.set_blocking(false);
    if send_quit && !ch.eof() {
        let _ = ch.write(b"\x1c");
        let mut buf = [0u8; 1024];
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline && !ch.eof() {
            match ch.read(&mut buf) {
                Ok(n) if n > 0 => {}
                _ => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
    sess.set_blocking(true);
    let _ = ch.close();
    let _ = ch.wait_close();
    let _ = sess.disconnect(Some(ssh2::DisconnectCode::ByApplication), "bobcat-cli closing", None);
}

/// Intel AMT Serial over LAN through the redirection port (16994); ipmitool cannot talk to AMT's SOL.
/// Press ~. (at the start of a line) or Ctrl+\\ to disconnect.
fn console_amt_sol(args: &Args, pass: &str) -> Result<(), String> {
    install_signal_handlers();
    let ip = args.ip.as_str();
    let user = if args.user.is_empty() { "admin" } else { args.user.as_str() };
    let (rport, rpin) = amt_redir_target(args);
    let (writer, mut reader) = amt_redir::sol_open(ip, rport, user, pass, rpin)?;
    eprintln!("Connected to the AMT serial console of {ip}. Press ~. (at the start of a line) or Ctrl+\\ to disconnect.");
    let raw = RawMode::enter()?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let rx = thread::spawn(move || {
        let mut out = std::io::stdout();
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            match reader.next() {
                Ok(Some(d)) => {
                    out.write_all(&d).ok();
                    out.flush().ok();
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
        stop2.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let mut buf = vec![0u8; 4096];
    let (mut line_start, mut tilde) = (true, false);
    'run: while !signaled() && !stop.load(std::sync::atomic::Ordering::SeqCst) {
        if stdin_ready(100) {
            let n = std::io::stdin().read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            let mut send: Vec<u8> = Vec::new();
            for &b in &buf[..n] {
                if b == 0x1c {
                    break 'run; // Ctrl+\\
                }
                if tilde {
                    tilde = false;
                    if b == b'.' {
                        break 'run;
                    }
                    send.push(b'~');
                }
                if line_start && b == b'~' {
                    tilde = true;
                    line_start = false;
                    continue;
                }
                line_start = b == b'\r' || b == b'\n';
                send.push(b);
            }
            if writer.send(&send).is_err() {
                break;
            }
        }
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    writer.close();
    let _ = rx.join();
    drop(raw);
    eprintln!("\n[disconnected]");
    Ok(())
}

/// Serial console through the iDRAC's SSH shell (`console com2`), with the
/// credentials handled in-process by ssh2 (nothing on a command line).
/// The SSH identification line the BMC sends first (iLO 4: `SSH-2.0-mpSSH_0.2.1`).
fn ssh_ident(ip: &str) -> Option<String> {
    let addr = format!("{ip}:22").parse().ok()?;
    let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).ok()?;
    tcp.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while line.len() < 255 && tcp.read(&mut b).ok()? == 1 && b[0] != b'\n' {
        line.push(b[0]);
    }
    Some(String::from_utf8_lossy(&line).trim().to_string())
}

/// Is this BMC an HPE iLO? `BOBCAT_BMC=ilo|idrac` decides, else the SSH banner (iLO 4: mpSSH).
fn is_ilo(ip: &str) -> bool {
    match std::env::var("BOBCAT_BMC").ok().as_deref() {
        Some("ilo") => return true,
        Some("idrac") => return false,
        _ => {}
    }
    ssh_ident(ip).is_some_and(|l| l.contains("mpSSH"))
}

/// iLO: the SSH session is the iLO's own CLI. Open a shell, show what it prints until its prompt,
/// then start the virtual serial port with `vsp` (leave it with ESC then `(`). `BOBCAT_ILO_VSP=0`
/// stays in the CLI (to look around: `help`, `show /map1`).
fn ilo_ssh_start(sess: &Session, ch: &mut ssh2::Channel, echo: &mut dyn FnMut(&[u8])) -> Result<(), String> {
    ch.shell().map_err(|e| e.to_string())?;
    sess.set_timeout(5000);
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    while !String::from_utf8_lossy(&seen).contains("hpiLO->") {
        match ch.read(&mut buf) {
            Ok(0) | Err(_) => break, // no prompt (or it ends differently): go on anyway
            Ok(n) => {
                echo(&buf[..n]);
                seen.extend_from_slice(&buf[..n]);
            }
        }
    }
    sess.set_timeout(0);
    if std::env::var("BOBCAT_ILO_VSP").is_ok_and(|v| v == "0") {
        return Ok(());
    }
    ch.write_all(b"vsp\r").map_err(|e| e.to_string())
}

const ILO_IPMI_HINT: &str = "If the connection failed, IPMI over LAN is probably off on the iLO (it is by default): iLO web page, Administration > Access Settings > IPMI/DCMI over LAN. The BIOS also has to redirect its console to the virtual serial port (RBSU > System Options > Serial Port Options).";

fn console_ssh(ip: &str, user: &str, pass: &str, trust_new: bool) -> Result<(), String> {
    /// Why the console loop ended
    enum End {
        /// user typed ~.
        Local,
        /// the server closed the session
        Remote,
        /// our terminal went away or we were told to stop (SIGTERM/SIGHUP/SIGINT)
        Signal,
    }
    install_signal_handlers();
    let sess = connect(ip, user, pass, trust_new)?;
    let mut ch = sess.channel_session().map_err(|e| e.to_string())?;
    let (cols, rows) = term_size();
    ch.request_pty("xterm", None, Some((cols, rows, 0, 0))).map_err(|e| e.to_string())?;
    if is_ilo(ip) {
        ilo_ssh_start(&sess, &mut ch, &mut |b| {
            let mut o = std::io::stdout();
            o.write_all(b).ok();
            o.flush().ok();
        })?;
        if std::env::var("BOBCAT_ILO_VSP").is_ok_and(|v| v == "0") {
            eprintln!("\nConnected to the CLI of the iLO {ip} (`exit` leaves it). Press ~. (at the start of a line) or Ctrl+\\ to disconnect.");
        } else {
            eprintln!("\nConnected to the virtual serial port of the iLO {ip} (leave it with ESC then `(`). Press ~. (at the start of a line) or Ctrl+\\ to disconnect.");
        }
    } else {
        ch.exec("console com2").map_err(|e| e.to_string())?;
        eprintln!("Connected to the serial console of {ip}. Press ~. (at the start of a line) or Ctrl+\\ to disconnect.");
    }

    let raw = RawMode::enter()?;
    sess.set_blocking(false);
    let mut out = std::io::stdout();
    let mut buf = vec![0u8; 8192];
    let mut line_start = true; // for the ~. escape
    let mut tilde = false;
    // tell the iDRAC when the local terminal is resized (a window-change request; the channel is
    // non-blocking, so a request that would block is kept and retried on the next pass)
    let mut size = (cols, rows);
    let mut resize_pending = false;
    let end = 'run: loop {
        if signaled() {
            break End::Signal;
        }
        let now = term_size();
        if now != size {
            size = now;
            resize_pending = true;
        }
        if resize_pending {
            resize_pending = ch
                .request_pty_size(size.0, size.1, None, None)
                .err()
                .is_some_and(|e| std::io::Error::from(e).kind() == std::io::ErrorKind::WouldBlock);
        }
        // server -> terminal
        match ch.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                out.write_all(&buf[..n]).ok();
                out.flush().ok();
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => break End::Remote,
        }
        if ch.eof() {
            break End::Remote;
        }
        // terminal -> server (wait up to 10ms for a key)
        if stdin_ready(10) {
            let n = std::io::stdin().read(&mut buf).unwrap_or(0);
            if n == 0 {
                break End::Signal; // stdin closed: the terminal is gone
            }
            let mut send: Vec<u8> = Vec::new();
            for &b in &buf[..n] {
                if tilde {
                    tilde = false;
                    if b == b'.' {
                        break 'run End::Local;
                    }
                    send.push(b'~');
                }
                if line_start && b == b'~' {
                    tilde = true;
                    line_start = false;
                    continue;
                }
                line_start = b == b'\r' || b == b'\n';
                send.push(b);
            }
            let mut off = 0;
            while off < send.len() {
                match ch.write(&send[off..]) {
                    Ok(w) => off += w,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1))
                    }
                    Err(_) => break 'run End::Remote,
                }
            }
        }
    };
    // Every way out hangs up properly so the iDRAC releases the serial device.
    ssh_goodbye(&sess, &mut ch, !matches!(end, End::Remote));
    drop(raw); // restore the terminal before printing
    match end {
        End::Local | End::Signal => eprintln!("\n[disconnected]"),
        End::Remote => eprintln!("\n[connection closed]"),
    }
    Ok(())
}

fn go(args: Args) -> Result<(), String> {
    if args.check {
        return if check(args.install) { Ok(()) } else { Err("required packages are missing".into()) };
    }
    #[cfg(not(unix))]
    if args.console.is_some() {
        return Err(CONSOLE_NOT_ON_WINDOWS.into());
    }
    // The iDRAC login is only needed for racadm over SSH, SOL and the SSH console;
    // --console vnc uses the VNC password instead.
    let needs_login = args.amt
        || args.power.is_some()
        || !args.enable.is_empty()
        || !args.disable.is_empty()
        || !args.disconnect.is_empty()
        || matches!(args.console, Some(Console::Sol) | Some(Console::Ssh));
    let needs_host = !matches!(args.console, Some(Console::Usb) | Some(Console::Serial));
    if needs_host && (args.ip.is_empty() || args.user.is_empty()) {
        return Err("--ip and --user are required (--console usb and serial need neither)".into());
    }
    if args.forget {
        let login = keychain::forget(&args.user, &args.ip)?;
        let vnc = keychain::forget("", &args.ip)?;
        println!(
            "{}",
            match (login, vnc) {
                (true, true) => "Removed the saved login and VNC passwords.",
                (true, false) => "Removed the saved login password.",
                (false, true) => "Removed the saved VNC password.",
                (false, false) => "No saved passwords.",
            }
        );
        return Ok(());
    }
    let mut from_keychain = false;
    let pass = match args.pass.clone() {
        Some(p) => p,
        None if needs_login => match keychain::load(&args.user, &args.ip) {
            Some(p) => {
                from_keychain = true;
                p
            }
            None => rpassword::prompt_password(format!("Password for {}@{}: ", args.user, args.ip))
                .map_err(|e| e.to_string())?,
        },
        None => String::new(),
    };
    if !args.amt && args.power.is_none() && args.enable.is_empty() && args.disable.is_empty() && args.disconnect.is_empty() && args.console.is_none() {
        println!("Target: {}@{}", args.user, args.ip);
        return Ok(());
    }
    // VNC console: --vncpass / BOBCAT_VNC_PASS, then the keychain, then the prompt
    // (but not before --enable vnc, which asks for the new VNC password itself)
    let mut vnc_from_keychain = false;
    let vncpass = match (args.console, args.vncpass.clone()) {
        (Some(Console::Vnc), Some(p)) => p,
        (Some(Console::Vnc), None) if args.enable.contains(&Feature::Vnc) || args.amt => String::new(),
        (Some(Console::Vnc), None) => match keychain::load("", &args.ip) {
            Some(p) => {
                vnc_from_keychain = true;
                p
            }
            None => rpassword::prompt_password("VNC password: ").map_err(|e| e.to_string())?,
        },
        _ => String::new(),
    };
    act(&args, &pass, &vncpass).map_err(|e| {
        if from_keychain || vnc_from_keychain {
            format!("{e}\n(a password came from the keychain; --forget removes it, --save stores a new one)")
        } else {
            e
        }
    })?;
    // Only a password that just worked is worth saving.
    if args.save {
        if needs_login && !from_keychain && !pass.is_empty() {
            keychain::save(&args.user, &args.ip, &pass)?;
            eprintln!("Saved the login password for {}@{} in the keychain.", args.user, args.ip);
        }
        if args.console == Some(Console::Vnc) && !vnc_from_keychain && !vncpass.is_empty() {
            keychain::save("", &args.ip, &vncpass)?;
            eprintln!("Saved the VNC password for {} in the keychain.", args.ip);
        }
    }
    Ok(())
}

fn act(args: &Args, pass: &str, vncpass: &str) -> Result<(), String> {
    if args.enable.contains(&Feature::Html5) && args.enable.contains(&Feature::Java) {
        return Err("--enable html5 and --enable java select different consoles; pick one".into());
    }
    let mut amt_rfb: Option<String> = None;
    if args.amt {
        amt_rfb = amt_act(args, pass)?;
    } else if !args.enable.is_empty() || !args.disable.is_empty() || !args.disconnect.is_empty() {
        let sess = connect(&args.ip, &args.user, pass, args.trust_new_hostkey)?;
        configure(&sess, args)?;
        disconnect(&sess, &args.disconnect)?;
    }
    if !args.amt && args.power.is_some() {
        ilo_power(args, pass)?;
    }
    match args.console {
        Some(Console::Sol) if args.amt => console_amt_sol(args, pass)?,
        Some(Console::Ssh) if args.amt => {
            return Err("with --amt, --console works with vnc (the KVM) and sol (Serial over LAN); there is no SSH".into());
        }
        Some(Console::Sol) => console_sol(&args.ip, &args.user, pass)?,
        Some(Console::Ssh) => console_ssh(&args.ip, &args.user, pass, args.trust_new_hostkey)?,
        Some(Console::Vnc) => {
            // --enable vnc together with --console vnc and no --vncpass: ask now, after enabling
            let prompted;
            let vncpass = if let Some(p) = amt_rfb.as_deref().filter(|_| vncpass.is_empty()) {
                p
            } else if vncpass.is_empty() && args.amt {
                "" // the bridged AMT KVM needs no VNC password
            } else if vncpass.is_empty() {
                prompted = rpassword::prompt_password("VNC password: ").map_err(|e| e.to_string())?;
                prompted.as_str()
            } else {
                vncpass
            };
            // the AMT KVM is reached through the redirection port 16994 and bridged to a local port
            // (the device's own 5900 port could not be enabled on the test device); no VNC password
            let (host, port, tls) = if args.amt {
                let (rport, rpin) = amt_redir_target(args);
                let local = amt_redir::kvm_bridge(&args.ip, rport, &args.user, pass, rpin)?;
                println!("AMT KVM bridged to 127.0.0.1:{local}");
                ("127.0.0.1".to_string(), local, false)
            } else {
                (args.ip.clone(), args.port, !args.notls)
            };
            vnc_text::run(&host, port, tls, vncpass, args.trust_new_hostkey, args.relearn)?
        }
        Some(Console::Usb) => {
            #[cfg(unix)]
            usb_kvm::console()?;
            #[cfg(not(unix))]
            return Err(CONSOLE_NOT_ON_WINDOWS.into());
        }
        Some(Console::Serial) => {
            #[cfg(unix)]
            {
                let device = match &args.serial_port {
                    Some(p) => p.clone(),
                    None => {
                        let found = serial::candidates();
                        match found.as_slice() {
                            [one] => one.clone(),
                            [] => return Err("no USB serial adaptor found (plug it in, or give --serial-port DEVICE)".into()),
                            many => return Err(format!("more than one serial device: {}; choose one with --serial-port", many.join(", "))),
                        }
                    }
                };
                serial::console(&device, args.baud, args.data_bits, args.parity, args.stop_bits)?;
            }
            #[cfg(not(unix))]
            return Err(CONSOLE_NOT_ON_WINDOWS.into());
        }
        None => {}
    }
    Ok(())
}

/// Run a racadm command and show what it said; a failure is shown, not fatal (for example
/// `vmdisconnect` has nothing to do when no virtual media is connected).
fn run_show(sess: &Session, cmd: &str) {
    match run(sess, cmd) {
        Ok(out) => println!("[ok]   {cmd}{}", if out.trim().is_empty() { String::new() } else { format!(": {}", out.trim()) }),
        Err(e) => println!("[--]   {e}"),
    }
}

/// One row of `racadm getssninfo`.
struct IdracSession {
    id: String,
    kind: String,
    user: String,
}

/// The iDRAC's sessions. The table is fixed-width text: `SSNID Type User IP Date`, where the type
/// can hold single spaces ("Virtual Console") and columns are separated by two or more.
fn sessions(sess: &Session) -> Result<Vec<IdracSession>, String> {
    let out = run(sess, "racadm getssninfo")?;
    let mut list = Vec::new();
    for line in out.lines() {
        let line = line.trim_end();
        let Some((id, rest)) = line.trim_start().split_once(char::is_whitespace) else { continue };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            continue; // header, dashes, blank
        }
        let rest = rest.trim_start();
        let (kind, after) = match rest.find("  ") {
            Some(i) => (&rest[..i], rest[i..].trim_start()),
            None => (rest, ""),
        };
        let user = after.split_whitespace().next().unwrap_or("");
        list.push(IdracSession { id: id.to_string(), kind: kind.trim().to_string(), user: user.to_string() });
    }
    Ok(list)
}

/// Close every session of one type, by session ID.
fn close_type(sess: &Session, kind: &str) -> Result<(), String> {
    let found: Vec<IdracSession> = sessions(sess)?.into_iter().filter(|s| s.kind.eq_ignore_ascii_case(kind)).collect();
    if found.is_empty() {
        println!("[--]   no {kind} session");
    }
    for s in found {
        println!("closing session {} ({}, user {})", s.id, s.kind, s.user);
        run_show(sess, &format!("racadm closessn -i {}", s.id));
    }
    Ok(())
}

/// `--disconnect`: end virtual media and/or sessions.
fn disconnect(sess: &Session, what: &[Disconnect]) -> Result<(), String> {
    let all = what.contains(&Disconnect::All);
    if what.contains(&Disconnect::List) {
        print!("{}", run(sess, "racadm getssninfo")?);
    }
    if all || what.contains(&Disconnect::Media) {
        // client virtual media (the image a console mapped), then a network remote image,
        // then any session the iDRAC still lists as Virtual Media
        run_show(sess, "racadm vmdisconnect");
        run_show(sess, "racadm remoteimage -d");
        if sessions(sess)?.iter().any(|s| s.kind.eq_ignore_ascii_case("Virtual Media")) {
            close_type(sess, "Virtual Media")?;
        }
    }
    for w in what {
        if let Some(kind) = w.session_type() {
            close_type(sess, kind)?;
        }
    }
    if all || what.contains(&Disconnect::Sessions) {
        // closes every session but the one this runs in
        run_show(sess, "racadm closessn -a");
    }
    Ok(())
}

/// Everything `--amt` asks for. Returns the RFB password it set, if any (for `--console vnc`).
/// Does the AMT device get TLS? --tls / --notls decide; otherwise it is used when port 16993 answers.
fn amt_tls(args: &Args) -> bool {
    if args.tls {
        true
    } else if args.notls {
        false
    } else {
        amt_redir::tls_available(&args.ip)
    }
}

/// The redirection port (SOL, KVM) and, with TLS, the certificate check for it.
fn amt_redir_target(args: &Args) -> (u16, Option<amt_redir::Pin>) {
    if amt_tls(args) {
        let (ip, trust_new) = (args.ip.clone(), args.trust_new_hostkey);
        (16995, Some(Box::new(move |t| vnc_text::check_pin(&ip, t, trust_new))))
    } else {
        (16994, None)
    }
}

fn amt_act(args: &Args, pass: &str) -> Result<Option<String>, String> {
    if !args.disconnect.is_empty() {
        return Err("--disconnect is for iDRAC sessions, not --amt".into());
    }
    if args.enable.iter().chain(&args.disable).any(|f| !matches!(f, Feature::Vnc | Feature::Sol | Feature::Ider)) {
        return Err("with --amt, --enable / --disable take vnc (the KVM's own port 5900), sol and ider".into());
    }
    let tls = amt_tls(args);
    let (ip, trust_new) = (args.ip.clone(), args.trust_new_hostkey);
    let pin: Option<amt_redir::Pin> = if tls { Some(Box::new(move |t| vnc_text::check_pin(&ip, t, trust_new))) } else { None };
    let device = amt::Amt::new(&args.ip, args.amt_port.unwrap_or(if tls { 16993 } else { 16992 }), &args.user, pass, pin);
    let nothing = !args.info && !args.amt_diagnose_kvm && args.amt_redir_test.is_none() && args.power.is_none() && args.boot.is_none() && args.ider_cd.is_none() && args.ider_floppy.is_none() && args.enable.is_empty() && args.disable.is_empty() && args.console.is_none();
    if args.info || nothing {
        device.info()?;
    }
    if args.enable.iter().chain(&args.disable).any(|f| matches!(f, Feature::Sol | Feature::Ider)) {
        let (mut sol, mut ider) = device.redirection()?;
        for f in &args.enable {
            match f {
                Feature::Sol => sol = true,
                Feature::Ider => ider = true,
                _ => {}
            }
        }
        for f in &args.disable {
            match f {
                Feature::Sol => sol = false,
                Feature::Ider => ider = false,
                _ => {}
            }
        }
        device.set_redirection(sol, ider)?;
        println!("[changed] AMT redirection: Serial over LAN {}, IDE-R {}", if sol { "on" } else { "off" }, if ider { "on" } else { "off" });
    }
    // IDE-R: the session has to be open before the machine boots from the image
    let mut ider_session = None;
    if args.ider_cd.is_some() || args.ider_floppy.is_some() {
        install_signal_handlers();
        let (rport, rpin) = amt_redir_target(args);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stats = std::sync::Arc::new(amt_ider::IderStats::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let (ip, user, pw) = (args.ip.clone(), args.user.clone(), pass.to_string());
        let (cd, fl) = (args.ider_cd.clone(), args.ider_floppy.clone());
        let start = match args.ider_start {
            IderStartArg::Reboot => amt_ider::IderStart::OnReboot,
            IderStartArg::Graceful => amt_ider::IderStart::Graceful,
            IderStartArg::Now => amt_ider::IderStart::Now,
        };
        let (stop2, stats2) = (stop.clone(), stats.clone());
        let handle = thread::spawn(move || amt_ider::run(&ip, rport, &user, &pw, rpin, fl.as_deref(), cd.as_deref(), start, stop2, stats2, Some(tx)));
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(())) => println!("IDE-R session open: {} {}(the machine uses it {})", if args.ider_cd.is_some() { "CD/DVD" } else { "" }, if args.ider_floppy.is_some() { "floppy " } else { "" }, match args.ider_start { IderStartArg::Reboot => "at its next boot", IderStartArg::Graceful => "after a graceful shutdown", IderStartArg::Now => "now" }),
            Ok(Err(e)) => return Err(format!("IDE-R: {e}{}", if e.contains("refused") { " (is IDE-R enabled? add --enable ider)" } else { "" })),
            Err(_) => return Err("IDE-R: the device did not accept the session in 30 s".into()),
        }
        ider_session = Some((stop, stats, handle));
    }
    let boot = if args.ider_boot {
        if args.ider_cd.is_none() && args.ider_floppy.is_none() {
            return Err("--ider-boot needs --ider-cd or --ider-floppy".into());
        }
        Some(if args.ider_cd.is_some() { Boot::IderCd } else { Boot::IderFloppy })
    } else {
        args.boot
    };
    if let Some(b) = boot {
        match b.source() {
            None => device.boot_status()?,
            Some(src) => {
                device.set_boot(src, args.boot_sol)?;
                println!("boot setting saved; it applies at the next power-on or reset{}", if args.power.is_none() { " (add --power on / reset / cycle to start it now)" } else { "" });
            }
        }
    }
    if let Some(p) = args.power {
        match p.amt_state() {
            None => println!("power: {}", amt::power_name(device.power_state()?)),
            Some(state) => {
                if p != Power::On && !args.yes {
                    let name = p.to_possible_value().map(|v| v.get_name().to_string()).unwrap_or_default();
                    let ans = rpassword::prompt_password(format!("Really send power action `{name}` to {}? Type yes: ", args.ip)).map_err(|e| e.to_string())?;
                    if ans.trim() != "yes" {
                        return Err("stopped".into());
                    }
                }
                device.set_power(state)?;
                println!("power change requested (state {state}); the device is now {}", amt::power_name(device.power_state()?));
            }
        }
    }
    if let Some((stop, stats, handle)) = ider_session {
        println!("Serving the image(s); press Ctrl+C to end the IDE-R session.");
        let mut last = std::time::Instant::now();
        while !signaled() && !handle.is_finished() {
            thread::sleep(Duration::from_millis(300));
            if last.elapsed() >= Duration::from_secs(10) {
                last = std::time::Instant::now();
                use std::sync::atomic::Ordering::Relaxed;
                println!("IDE-R: {} MB of image sent ({} KB in, {} KB out)", stats.image_bytes.load(Relaxed) / 1_048_576, stats.bytes_from_amt.load(Relaxed) / 1024, stats.bytes_to_amt.load(Relaxed) / 1024);
            }
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        return match handle.join() {
            Ok(Ok(())) => {
                println!("IDE-R session ended");
                Ok(None)
            }
            Ok(Err(e)) => Err(format!("IDE-R: {e}")),
            Err(_) => Err("IDE-R thread panicked".into()),
        };
    }
    if let Some(p) = &args.amt_redir_test {
        if p.eq_ignore_ascii_case("bridge") {
            // the KVM bridge on its own, for any VNC viewer
            if device.is_this_machine() {
                eprintln!("warning: the AMT device reports this machine's host name; a viewer on this machine shows its own window inside the captured screen (cascading copies). View it from another machine or on a second display.");
            }
            let (rport, rpin) = amt_redir_target(args);
            let local = amt_redir::kvm_bridge(&args.ip, rport, &args.user, pass, rpin)?;
            println!("AMT KVM bridged to 127.0.0.1:{local}: connect a VNC viewer there (Ctrl+C stops)");
            loop {
                thread::sleep(Duration::from_secs(3600));
            }
        }
        let proto: &[u8; 4] = match p.to_ascii_uppercase().as_str() {
            "SOL" => b"SOL ",
            "IDER" => b"IDER",
            "KVMR" | "KVM" => b"KVMR",
            _ => return Err("--amt-redir-test takes SOL, IDER, KVMR or BRIDGE".into()),
        };
        if amt_tls(args) {
            return Err("--amt-redir-test SOL/IDER/KVMR talks to the plain port; use --notls, or --amt-redir-test BRIDGE, or --console sol".into());
        }
        amt_redir::test(&args.ip, 16994, proto, &args.user, pass)?;
        return Ok(None);
    }
    if args.amt_diagnose_kvm {
        let pw = match args.vncpass.clone() {
            Some(p) => p,
            None => rpassword::prompt_password("RFB password to try (8 characters: upper, lower, digit, special): ").map_err(|e| e.to_string())?,
        };
        amt::check_rfb_password(&pw)?;
        device.kvm_diagnose(&pw)?;
        return Ok(None);
    }
    let mut rfb = None;
    if args.enable.contains(&Feature::Vnc) {
        let pw = match args.vncpass.clone() {
            Some(p) => {
                amt::check_rfb_password(&p)?;
                p
            }
            None => {
                // typed without echo, so ask twice and say what is wrong; three tries
                println!("The AMT KVM (VNC) needs its own password, not the admin one: exactly 8 characters with an upper-case letter, a lower-case letter, a digit and a special character.");
                let mut chosen = None;
                for _ in 0..3 {
                    let p = rpassword::prompt_password("New VNC (RFB) password: ").map_err(|e| e.to_string())?;
                    if let Err(e) = amt::check_rfb_password(&p) {
                        println!("{e}");
                        continue;
                    }
                    if rpassword::prompt_password("Repeat it: ").map_err(|e| e.to_string())? != p {
                        println!("the two entries differ");
                        continue;
                    }
                    chosen = Some(p);
                    break;
                }
                chosen.ok_or("no valid VNC password entered")?
            }
        };
        device.kvm_enable(&pw)?;
        println!("[changed] AMT KVM enabled: VNC on {}:5900 with the new password", args.ip);
        rfb = Some(pw);
    }
    if args.disable.contains(&Feature::Vnc) {
        device.kvm_disable()?;
        println!("[changed] AMT KVM disabled (port 5900 off)");
    }
    Ok(rfb)
}

fn configure(sess: &Session, args: &Args) -> Result<(), String> {
    if is_ilo(&args.ip) {
        // an iLO has no racadm: only IPMI over LAN (for Serial over LAN) can be switched here
        for f in args.enable.iter().chain(&args.disable) {
            if *f != Feature::Sol {
                return Err("for an iLO only --enable/--disable sol (IPMI over LAN) is supported".into());
            }
        }
        let mut cli = IloCli::open(sess)?;
        let r = (|| {
            if args.enable.contains(&Feature::Sol) {
                ilo_ipmi(&mut cli, true)?;
            }
            if args.disable.contains(&Feature::Sol) {
                ilo_ipmi(&mut cli, false)?;
            }
            Ok(())
        })();
        cli.close();
        return r;
    }
    for f in &args.enable {
        match f {
            Feature::Vnc => enable_vnc(sess, args.vncpass.as_deref(), args.port, args.sslebl, args.timeout)?,
            Feature::Html5 => enable_console(sess, 2)?,
            Feature::Java => enable_console(sess, 1)?,
            Feature::Sol => enable_sol(sess)?,
            Feature::Ider => return Err("--enable ider is for an Intel AMT device (add --amt)".into()),
        }
    }
    for f in &args.disable {
        match f {
            Feature::Vnc => disable_vnc(sess)?,
            Feature::Html5 | Feature::Java | Feature::Sol | Feature::Ider => {
                return Err("--disable is only supported for vnc".into())
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match go(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
