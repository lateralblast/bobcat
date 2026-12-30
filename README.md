<img src="bobcat.png" alt="bobcat" width="110" align="right">

# bobcat

Version: 2.2.7

**B**MC **O**ut-of-band **B**rowser, **C**onsole **A**ccess **T**ool: a command line tool and a desktop app for
reaching the consoles of remote machines. They open graphical and text consoles on Dell iDRAC, HP iLO 4 and Intel AMT
(vPro) management controllers, and on a Mac's Screen Sharing and Windows Remote Desktop. They also open text consoles on
a serial port through a USB serial adaptor, and show a server's screen and take its keyboard and mouse through a USB
KVM adaptor. Bobcat sets the remote services up, and adds copy and paste and an on-screen keyboard. Licensed under
CC BY-NC-SA 4.0 (`LICENSE.md`).

| Program | What it is |
|---|---|
| `bobcat-cli` | Command line: enables and disables iDRAC services, opens text consoles in your terminal, and shows the VNC console **as text**. With `--amt`: Intel AMT info, power, boot source, IDE-R virtual media, Serial over LAN and the KVM. With `--console serial` or `--console usb`: a serial adaptor's console, or a server's screen through a USB KVM adaptor, as text. |
| `bobcat` | Desktop app (Tauri 2): graphical consoles (iDRAC VNC, HTML5 and Java, iLO 4, Intel AMT, a Mac's Screen Sharing, Windows RDP, a USB KVM adaptor), SSH, Serial over LAN and serial adaptor terminals, on-screen keyboard, copy and paste. |

## Introduction

Why Bobcat? It is two programs, a desktop app and a command line tool.

Currently, to open a remote console on an iDRAC, an iLO or an Intel AMT device, you have to use a different tool or browser for each.
A browser means logging in to the management web interface, finding the virtual console link, clicking on it,
opening another window, and so on. Often this needs a specific version of a web browser, pop ups enabled, ad blockers turned off, etc.
These interfaces also often have no copy and paste, or an on-screen keyboard.
Another annoyance was having to remember the commands, or the places in the web interface, to enable or disable services and to kill hung sessions.

I thought it would be far easier and faster to talk to the services directly, rather than going through different browsers and tools.
Bobcat uses the same protocols and gives you the same functionality, but in one tool. It also adds copy and paste.
Besides enabling and disabling the remote console services, the CLI can connect to some of them.
The text based services (IPMI Serial over LAN with `ipmitool`, SSH, and Intel AMT's own Serial over LAN) are supported directly. Where a console is graphical
but shows text, `bobcat-cli` can read the VNC screen with OCR (`tesseract`) and print it as real text, and the app's Copy does the same on the HTML5 and
Java consoles (HTML5 on Linux, Java on macOS and Linux), so the text can be copied.
A console on a USB serial adaptor (for example a server's serial port) can be opened as text in the app or the CLI, and an
"Analog VGA+KM to USB Adapter" lets you see a server's screen and use its keyboard and mouse from this computer, with copy
and paste.

Bobcat is tested only on the hardware I have (see the table below), and `CHANGELOG.md` and `TODO.md` say what is still untried. Reports and test devices for other hardware are welcome.

## Platforms and requirements

- macOS, Linux and Windows. The Windows CLI has no console modes yet (see Known issues).
- `ipmitool` for Serial over LAN, `tesseract` for OCR, and a Java runtime for the Java consoles (macOS downloads one). `bobcat-cli --check` reports what is missing and `--check --install` installs it.
- HP iLO's HTML5 console needs an Advanced licence.
- Not covered: iLO 5 and 6 (they use a different console and have no Java applet) and iDRAC9 (untested).
- Certificates and SSH host keys are pinned on first use, and the **Remember** checkbox keeps passwords in the OS keychain.

## Getting it

Installers (`.dmg`, `.deb`, `.rpm`, `.AppImage`, Windows setup) and the CLI binaries are on the project's GitHub Releases
page, or you can build them yourself (see Building installers).

To try it: run `bobcat-cli --ip <idrac> --check`, or start the app and pick a protocol.

## Supported protocols

| Protocol (app selector) | Reaches | Used for | App | CLI | Status |
|---|---|---|---|---|---|
| VNC | Dell iDRAC VNC server (TLS, certificate pinned) | graphical console, drawn in the app; as text in the CLI (`--console vnc`) | yes | yes | tested (iDRAC8) |
| HTML5 | Dell iDRAC's own web console, or HP iLO 4 (recognised by itself; needs an Advanced licence) | graphical console in a child view | yes | no | iDRAC8 tested; iLO 4 tested (login, picture, mouse; the server ignores the virtual keyboard) |
| Java | Dell iDRAC's, or HP iLO 4's, Java console | graphical console in a window docked to the app (needs Java; downloaded on macOS) | yes | no | iDRAC8 and iLO 4 tested |
| SSH | iDRAC (`console com2`) or HP iLO (iLO CLI, then `vsp`) | text console | yes | yes (`--console ssh`) | iDRAC8 tested; iLO tested in the CLI |
| SOL | any BMC with IPMI Serial over LAN (needs `ipmitool`) | text console | yes | yes (`--console sol`) | iDRAC8 tested |
| AMT | Intel AMT KVM (ports 16992/16993 and 16994/16995, TLS pinned) | graphical console; power, boot source and IDE-R virtual media | yes | yes (`--amt`) | tested (AMT 12) |
| AMT SOL | Intel AMT Serial over LAN | text console | yes | yes (`--amt --console sol`) | tested (AMT 12) |
| ARD | a Mac's Screen Sharing / Remote Management (Apple's login, security type 30) | graphical console | yes | no | tested against two Macs |
| RDP | Windows Remote Desktop (NLA/NTLM with a local account) | graphical console, text clipboard, desktop follows the window | yes | no | tested against Windows |
| Serial | a console's serial port through a USB serial adaptor (for example the FTDI FT232R, `/dev/cu.usbserial-*`) | text console; 8N1 at 9600 by default (other speeds and framings available) | yes | yes (`--console serial`) | tested on macOS with an FTDI FT232R (CLI and app) |
| USB KVM | an "Analog VGA+KM to USB Adapter" (USB 152a:8463) plugged into this computer, with the server's VGA and keyboard/mouse | graphical console, keyboard and mouse, paste, copy of the text | yes | yes (`--console usb`, text) | tested against a Dell R730 (text console, macOS) |

"Tested" means checked by the author against real hardware. The details, and what is still untried, are in
`CHANGELOG.md`, `TODO.md` and `RESEARCH.md`.

## Quick start

Run the app from source (Linux needs the Tauri 2 dependencies, WebKitGTK 4.1; no Node or npm):

```
cd gui/src-tauri
BOBCAT_VNC_PASS='<vnc password>' cargo run
```

Enter the iDRAC IP and password (prefilled from `BOBCAT_VNC_PASS`) and click Connect.

Or run the CLI from the repository root. `./bobcat` builds what is out of date and then runs it:

```
./bobcat --cli --ip <idrac> --console vnc   # bobcat-cli; other arguments go to it
./bobcat --gui                              # the desktop GUI
./bobcat --ios                              # the iPad/iPhone app in the Simulator (macOS, experimental)
```

Options for `./bobcat`: `--release` (optimized Rust build), `--rebuild`, `--no-build`, `--build-only`, `--features`,
`--simulators` (lists the iOS Simulators) and `--device <name|UDID>` (the Simulator to run on; a unique part of the name
will do, e.g. `--device duo` or `--device '18 pro'`). `./bobcat --help` lists them. `BOBCAT_*` variables are passed on,
also to the iOS app.

## The desktop app

![The Bobcat app: the VNC console view](docs/img/app-vnc.png)

*The desktop app (macOS shown). The toolbar picks the protocol, the host and the login. The second row has Copy, Paste,
the on-screen keyboard, the keyboard layout, the certificate button, Ctrl+Alt+Del, the text size and About.*

| HTML5 console | Java console |
|---|---|
| ![The HTML5 view](docs/img/app-html5.png) | ![The Java view](docs/img/app-java.png) |

*HTML5 and Java views before connecting. The HTML5 console opens inside this window under the toolbar; on macOS the Java
console's own window is docked over the same area.*

### Choosing a protocol

- **VNC** (the default): the graphical console. Host, port (5901 by default), the VNC password, and TLS (on by default).
- **HTML5**: the BMC's own web console. Dell iDRAC, or HP iLO, which bobcat recognises by itself. Needs the user name and password.
- **Java**: Dell's Java console, or HP iLO 4's, in a window of its own. Needs the user name and password.
- **AMT** and **AMT SOL**: the KVM and the serial console of an Intel AMT device. Host, user (usually `admin`) and the AMT password; no port or TLS setting.
- **ARD**: a Mac's Screen Sharing or Remote Management, drawn like VNC. Host, port 5900, and the Mac's user name and password. Apple's login is done by bobcat, and the picture then goes through a local bridge.
- **RDP**: Windows Remote Desktop, drawn like VNC. Host, port 3389, and a Windows user name and password (NLA login with a local account). Keyboard, mouse, picture and a text clipboard work. With Fit window the desktop follows the window size. No sound.
- **USB KVM**: a server's screen through an Analog VGA+KM to USB adaptor plugged into this computer. No host or login. See USB KVM adaptor below.
- **SSH** (the iDRAC's `console com2`) and **SOL** (IPMI Serial over LAN through `ipmitool`): text consoles. They need the iDRAC user name and password.
- **Serial**: a console on a USB serial adaptor. See Serial console below.

`BOBCAT_PROTOCOL=vnc|html5|java|amt|ssh|sol|amtsol`, `BOBCAT_USER` and `BOBCAT_PASS` set the starting values.

The **Remember** checkbox keeps the password in the OS keychain: the iDRAC login for SSH, SOL, HTML5 and Java (shared with
`bobcat-cli`), and the VNC password for VNC. Unticking it and connecting deletes the entry.

### Consoles

- **HTML5:** logs in to the iDRAC web interface (the certificate is checked against the pin first) and shows its HTML5
  console inside the main window, under the toolbar. A small certificate window flashes up for about 3 seconds while the
  viewer sets itself up. Disconnect, closing the app, Ctrl+C or SIGTERM disconnect the viewer and log the session out.
  The HTML5 viewer must be selected on the iDRAC (`bobcat-cli --enable html5`). The console is Dell's own page, so its
  keyboard, mouse and menus are Dell's. Bobcat's **Copy** (reads the screen with OCR; needs `tesseract-ocr`), **Paste**
  (types your clipboard in, US layout) and **text size** buttons work on it. The on-screen keyboard is not used.
- **Java** (macOS and 64-bit Linux; also an HP iLO 4, whose applet is run by a small host program, see CHANGELOG 2.0.2):
  logs in, downloads Dell's viewer from the iDRAC over the pinned connection, and runs it with `java` in a window of its
  own. The download is cached in `~/.config/bobcat/java-viewer/<ip>/` and reused unless the iDRAC's files change.
  The viewer cannot be embedded. On macOS, with the Accessibility permission, bobcat docks that window over the console
  area of the main window and keeps it there as the window moves or is resized. Its **Paste** (types your clipboard in as
  key presses) and **Copy** (reads the screen with OCR; needs the Screen Recording permission) buttons then work.
  `BOBCAT_JAVA_DOCK=0` turns docking off. The Java viewer must be selected on the iDRAC (`bobcat-cli --enable java`).
  - On macOS the viewer's native libraries are Intel-only, so it needs an x86_64 Java 8. The first time, bobcat asks and
    then downloads Azul Zulu 8 into `~/.config/bobcat/java` (checksum checked, nothing installed system-wide; Rosetta 2 is
    needed on Apple Silicon). `BOBCAT_JAVA=<path to java>` uses another runtime. On Linux `java` from the PATH is used.
  - Virtual media is off. `BOBCAT_JAVA_VM=1` keeps what the iDRAC asks for.
  - The viewer checks the iDRAC's certificate itself and warns when it does not chain to a known root. On macOS bobcat
    sets the viewer's "User's Certificate Store Path" (unless you have set your own) to `~/.config/bobcat/java-trust` and
    puts the iDRAC's certificate there once bobcat has checked it against its pin (trust on first use). The viewer's
    warning therefore does not appear. A changed certificate is refused by bobcat and never added.
  - Close the viewer's window or press Disconnect to end the session. The viewer's output is in
    `~/.config/bobcat/java-viewer/<ip>/viewer.log`.
- **VNC:** click the screen to send keyboard and mouse input. Compressed ZRLE updates are requested; set
  `BOBCAT_ENCODING=raw` to force uncompressed Raw.
- **TLS:** if VNC SSL encryption is enabled on the iDRAC (`bobcat-cli --enable vnc --sslebl Auto_Negotiate`), keep
  **TLS** ticked (it is by default). Untick it, or set `BOBCAT_TLS=0`, when the iDRAC's VNC is not encrypted. The iDRAC
  takes 10-15 seconds to complete the handshake. Its self-signed certificate is saved the first time you connect, and a
  changed one blocks the connection. The **Certificate** button (**Host key** for SSH) shows it and can trust a new one.
- **Keyboard:** the on-screen keyboard has US, UK, DE and FR layouts, can be dragged by its title bar, and works in every
  protocol. Click Shift, Ctrl, Alt or Meta first for combinations.
- **Paste** (button or Ctrl+Shift+V) types your clipboard into the console (US layout), or pastes into the terminal.
- **Copy text:** in VNC, drag over the text on screen to read it with OCR (needs `tesseract-ocr`; best on plain text
  consoles). In SSH and SOL it copies the selection, or the whole visible screen.
- **Text size:** the drop-down zooms the console. **Fit window** scales it to the window.
- Closing the window (or Ctrl+C) hangs up SSH and SOL sessions cleanly, so the iDRAC releases them.

### Serial console (USB serial adaptor)

A console's serial port on a USB serial adaptor. The FTDI FT232R is the one tested with: `/dev/cu.usbserial-*` on macOS,
`/dev/ttyUSB*` on Linux. Choose **Serial** in the app, or run `bobcat-cli --console serial`.

- The device is found by itself when one adaptor is plugged in. In the app, the Device box lists the adaptors found.
- The speed is 9600 by default. The app's Speed list and `--baud` offer 19200 to 115200.
- The framing is 8N1 by default: 8 data bits, no parity, one stop bit, and no flow control. The app's **Parameters** box
  takes the same form, so 7E2 means 7 data bits, even parity and 2 stop bits. The command line has `--data-bits`,
  `--parity none|even|odd` and `--stop-bits`.
- No host, login or password is used. The keyboard goes to the console as typed. Ctrl+\ disconnects in the CLI.
- Quit any other program that has the port open first. The port is not exclusive, but two programs typing into one
  console get in each other's way.
- Linux needs the user in the `dialout` group. Not on Windows.

### USB KVM adaptor

An "Analog VGA+KM to USB Adapter" (USB ID 152a:8463) takes a server's VGA video and its keyboard and mouse, and gives
them to this computer over one USB cable. Choose **USB KVM**. There is no host or login. Bobcat opens the adaptor and
shows the server's screen in the canvas, the way VNC does, so zoom, Fit window, Paste, Copy and the on-screen keyboard
work. Keyboard and mouse go back to the server through the adaptor.

Setup:

- Connect the adaptor's VGA to the server's video output and its keyboard and mouse to the server. Plug its USB cable
  into this computer.
- Quit the vendor's "USB Crash Cart Adapter" app first. While it holds the adaptor, bobcat cannot open it (the error is
  "access denied"). Only one program can use the adaptor at a time, so bobcat holds it while connected. Disconnect or
  closing the app releases it.
- On macOS, bobcat loads the adaptor's firmware from the vendor app's copy when the adaptor reports that it has none.
  `BOBCAT_KVM_FPGA=<file.fgz>` names another copy. Bobcat does not run the vendor's software: the video decoder was
  written from what the adaptor sends.

Copy reads the text straight from the picture, with no OCR, when the text is in the server's standard 8x16 console font
(the glyph table is `gui/ui/usb_font.js`). A selection with anything else falls back to OCR.

Tested so far: a Dell R730 in its text console on macOS (Apple Silicon). The picture, typed text (lower case, shifted
characters and Backspace), the pointer, Paste and Copy work. The command line shows the screen as text
(`bobcat-cli --console usb`; the mouse and graphical screens are not in the command line). Not checked yet: the mouse
wheel's direction, a graphical server screen, a change of the server's resolution while connected, and Linux and Windows.

If the picture stops short at the bottom, while the vendor's app shows fewer lines than the server, restart this
computer. That fixed it during testing; the cause is not known.

## Command line (`bobcat-cli`)

```
bobcat-cli --ip <iDRAC IP> --user <username> [--check [--install]]
           [--console sol|ssh|vnc [--tls|--notls] [--relearn]]
           [--enable vnc|html5|java|sol [--port 5901] [--sslebl Disabled] [--timeout 300]] [--disable vnc]
           [--disconnect list|media|iso|gui|vc|ssh|sol|sessions|all]
           [--amt [--amt-port 16992] [--info] [--power status|on|off|off-hard|cycle|reset|sleep|hibernate|nmi [--yes]]]
bobcat-cli --console serial|usb [...]     # no --ip or --user needed
```

`--ip` and `--user` are required except for `--check`, `--console serial` and `--console usb`.

**Credentials** stay off the command line where possible. Omit `--pass` to be prompted, or set `BOBCAT_PASS` (iDRAC
password) or `BOBCAT_VNC_PASS` (VNC password). Add `--save` to keep the iDRAC login password (for `--console sol`,
`--console ssh`, `--enable` and `--disable`) and the VNC password (for `--console vnc`) in the OS keychain (macOS Keychain,
Windows Credential Manager or Linux Secret Service). Later runs use them without prompting. `--forget` removes both for
that IP. SSH is done in-process, so no credentials appear in any process arguments. `--pass` and `--vncpass` do appear
there, if you use them.

### Configure the iDRAC

These run over SSH, using `racadm`.

| Option | Effect |
|---|---|
| `--enable vnc` | Sets the VNC password (prompted, `--vncpass` or `BOBCAT_VNC_PASS`; 1-8 alphanumeric characters), port (`--port`), SSL encryption (`--sslebl`) and idle timeout (`--timeout`), and enables the VNC server. `--disable vnc` turns it off. |
| `--enable html5` / `java` | Enables the virtual console and selects the HTML5 or Java viewer. |
| `--enable sol` | Enables IPMI over LAN, Serial over LAN and serial redirection. BIOS changes are staged for the next reboot. `bobcat-cli` never reboots the server. |

### End sessions

These run over SSH, using `racadm`.

| Option | Effect |
|---|---|
| `--disconnect media` (aliases `iso`, `vm`) | Disconnects virtual media (`racadm vmdisconnect`, then `racadm remoteimage -d`). Use it when a console was closed with an image still mapped and the iDRAC says "Virtual Media is currently unavailable". It also closes any session listed as Virtual Media. A comma list such as `gui,vc` combines them. |
| `--disconnect list` | Shows the iDRAC's sessions (`racadm getssninfo`) and ends nothing. |
| `--disconnect gui` | Closes the web interface (GUI) sessions, by session ID (`racadm closessn -i`). |
| `--disconnect vc` (alias `console`) | Closes the Virtual Console sessions (HTML5, Java). |
| `--disconnect ssh` | Closes the SSH sessions. The one `bobcat-cli` runs in cannot be closed and is left. |
| `--disconnect sol` | Closes the sessions the iDRAC lists as `SOL`: Serial over LAN (`--console sol`) and the serial console opened over SSH (`--console ssh`, `console com2`). The iDRAC lists both the same way. |
| `--disconnect sessions` | Closes every other iDRAC session (web, virtual console, virtual media) with `racadm closessn -a`. |
| `--disconnect all` | Both of the above, media first. |

### Consoles

| Option | What you get |
|---|---|
| `--console ssh` | The server's serial console through the iDRAC's SSH shell (`console com2`). Leave with `~.` at the start of a line, or `Ctrl+\`. |
| `--console sol` | The serial console over IPMI Serial over LAN, via `ipmitool`. Leave with `~.`. |
| `--console vnc` | The graphical VNC console **as text**, with keyboard input. TLS is on by default (`--notls` for plain VNC). Log in with the VNC password and leave with `~.` at the start of a line. |
| `--console serial` | A console on a USB serial adaptor, **as text**, with keyboard input. `--serial-port DEVICE` (found by itself when one adaptor is plugged in), `--baud` (9600 by default), `--data-bits` (5 to 8, default 8), `--parity none\|even\|odd` (default none) and `--stop-bits` (1 or 2, default 1). No flow control. Ctrl+\ disconnects. Linux needs the user in the `dialout` group. Not on Windows. |
| `--console usb` | The screen of an Analog VGA+KM to USB adaptor plugged into this computer, **as text**, with keyboard input. Quit the vendor's app first. Needs libusb: `libusb-1.0-0-dev` on Linux; on macOS libusb is built into the program, so Homebrew is not needed. Ctrl+\ disconnects. Not on Windows. |

The server has to send its console to serial for `ssh` and `sol` (see `--enable sol`).

**How `--console vnc` works.** The screen is cut into character cells. Each distinct character shape is named once, by
running `tesseract` over the screen and voting across all its occurrences. Every later refresh is read by exact shape
lookup, so it is quick and stable. It needs a text console with a fixed-size bitmap font (the Linux console, BIOS text
screens). Graphical screens are reported as "no text console detected". The learned character table is saved per iDRAC in
`~/.cache/bobcat/glyphs.json`, so later runs start faster. `--relearn` starts over. `BOBCAT_ONCE=1` prints the screen once
and exits, for scripts.

### Intel AMT (vPro)

Intel AMT uses WS-Management over HTTP digest on port 16992, or 16993 with TLS. Add `--amt`. `--ip` is the AMT address,
and `--user` its admin user, usually `admin`. `--amt-port` overrides the port. With TLS on the device (web services 16993,
redirection 16995) bobcat uses it automatically. `--tls` and `--notls` force the choice. The device's certificate is pinned
on first use.

| Option | Effect |
|---|---|
| `--amt` (or `--amt --info`) | Shows what the device reports: firmware, host name, provisioning, power state, redirection (SOL and IDE-R) and KVM state. |
| `--amt --power status\|on\|off\|off-hard\|cycle\|reset\|sleep\|hibernate\|nmi` | Shows or changes the power state. Everything except `on` and `status` asks you to type `yes` first (`--yes` skips that). Only the states the device offers in its current power state are accepted. |
| `--amt --enable vnc` | Turns on the AMT KVM: sets the RFB password (`--vncpass`, `BOBCAT_VNC_PASS` or the prompt; exactly 8 characters with an upper case letter, a lower case letter, a digit and a special character), opens VNC on port 5900 and enables the KVM service. `--disable vnc` turns it off. |
| `--amt --boot hdd\|pxe\|cd\|diag\|bios\|ider-cd\|ider-floppy\|normal\|status` | Chooses what the next start does: boot once from that device, enter the BIOS setup, clear the override, or show the boot settings. It powers nothing, so combine it with `--power on` (machine off) or `--power reset` or `cycle`. `--boot-sol` sends the BIOS and boot text to Serial over LAN (then use `--console sol`). |
| `--amt --ider-cd FILE.iso` / `--ider-floppy FILE.img` | Virtual media (IDE-R): serves the image read-only to the machine as a CD/DVD or floppy drive until Ctrl+C. `--ider-start reboot\|graceful\|now` says when the machine starts using it. To boot from it, give both in one command: `--amt --ider-cd x.iso --ider-boot --power reset`. `--ider-boot` is the same as `--boot ider-cd` (or `ider-floppy` for a floppy). The session opens before the boot setting and the power action. IDE-R must be enabled first: `--amt --enable ider`. |
| `--amt --enable sol\|ider` / `--disable ...` | Switches Serial over LAN and IDE-R on or off, leaving the other as it is. |
| `--amt --console vnc` | The text conversion of the AMT KVM screen, through the redirection port (16994, or 16995 with TLS) bridged to a local port. |
| `--amt --amt-redir-test BRIDGE` | The same bridge on its own. It prints a local port to point any VNC viewer at. View it from another machine than the one being captured, or the viewer's own window appears in the picture. |
| `--amt --console sol` | Serial over LAN through the redirection port (16994, or 16995 with TLS). ipmitool does not work with AMT's SOL, and SOL must be enabled in AMT. Disconnect with `~.` at the start of a line, or Ctrl+\\. In the desktop app: protocol "AMT SOL". |

In the desktop app, the AMT and AMT SOL entries show two extra rows: virtual media (ISO path, Browse, start mode, Mount,
Unmount, Mount and boot) and power and boot controls (Status, On, Reset, Cycle, Off, Next start, Enable IDE-R).

### HPE iLO power (no `--amt`)

`--power status|on|off|off-hard|reset|nmi` shows or changes the server's power with the iLO CLI's `POWER` verb over SSH.
`cycle`, `sleep` and `hibernate` are AMT-only. Everything except `on` and `status` asks you to type `yes` first (`--yes`
skips that). `--enable sol` and `--disable sol` switch the iLO's IPMI over LAN, which `--console sol` needs. `--console ssh`
opens the iLO's virtual serial port (`vsp`).

This was confirmed working on an iLO 4, though which actions were tried was not recorded. The serial consoles show the
boot process of a running server once BIOS serial redirection is set. The virtual serial port keeps no history, so
connect early in the boot to see the BIOS screens.

### Trust and packages

**Trust.** The iDRAC's SSH host key and TLS certificate are pinned the first time they are seen (trust on first use, saved
in `~/.config/bobcat/known_certs.json`, shared with the app). The connection is refused if they change.
`--trust-new-hostkey` accepts a changed key or certificate.

**Packages.** `bobcat-cli --check` verifies that `ipmitool`, `tesseract` and the GUI's libraries are installed. Add
`--install` to install missing ones (and `rpmbuild` and `gh`). It uses the platform's package manager: apt, dnf or zypper,
chosen from `/etc/os-release`; sudo prompts for its own password. On macOS it uses Homebrew, and Rosetta 2 on Apple
Silicon. The check also reports, without failing, whether Homebrew, Rosetta 2 (macOS), `rpmbuild` (Linux, for
`build.sh --package rpm`), `gh` (the GitHub CLI, for `build.sh --release`) and a Java runtime (for the Java console) are
present.

## How Bobcat compares

What Bobcat adds on top of the consoles the iDRAC offers. "Not offered" means the viewer has no such feature, as found on
an iDRAC8. This is not taken from Dell's documentation, and newer firmware or other viewers may differ. A stock VNC client
is any ordinary VNC viewer connected to the iDRAC's VNC server, where features depend on the client.

| | Bobcat | iDRAC HTML5 viewer (browser) | iDRAC Java viewer | Stock VNC client |
|---|---|---|---|---|
| **Paste** your clipboard into the console | Yes: VNC, HTML5, SSH, SOL (Ctrl+Shift+V); Java on macOS; USB KVM | Not offered | Not offered | Client-dependent |
| **Copy text** from the console screen | Yes: drag over the text and read it with OCR (VNC; HTML5 on Linux; Java on macOS). Exact for USB KVM's console font. Terminal selection (SSH, SOL). | Not offered | Not offered | Not offered (a screen is pixels) |
| Server clipboard text to your clipboard | Yes (VNC) | Not offered | Not offered | Client-dependent |
| **Text size** zoom and **Fit window** | Yes (VNC, HTML5) | Browser zoom only | Viewer scaling | Client-dependent |
| On-screen keyboard (US, UK, DE, FR) | Yes (VNC, AMT KVM, SSH, SOL) | Dell's own | Dell's own | Client-dependent |
| Several console types in one app | VNC, HTML5, Java, SSH, SOL, Intel AMT (KVM, SOL), ARD, RDP, USB KVM and serial adaptors | HTML5 only | Java only | VNC only |
| Embedded in the main window | VNC, HTML5, SSH, SOL, USB KVM, Serial (Java in its own window) | A browser tab | Its own window | Its own window |
| Certificate checking | Pinned on first use for web, VNC TLS, AMT TLS and SSH. A change blocks the connection. | Browser warning each time for a self-signed certificate | The viewer's own warning dialog | Client-dependent |
| Password in the OS keychain | Yes (Remember), shared with the CLI | Browser password manager | No | Client-dependent |
| Turn the console services on (VNC, HTML5, Java, SOL) | Yes: `bobcat-cli --enable ...` over SSH and racadm | In the iDRAC web interface | In the iDRAC web interface | No |
| Screen as **text** in a terminal | Yes: `bobcat-cli --console vnc` and `--console usb` | No | No | No |
| Session released when you disconnect | Yes (graceful logout; closing the app, Ctrl+C and SIGTERM too) | When the tab closes cleanly | Only when its window is closed | Client-dependent |
| Needs | Nothing extra for VNC, HTML5, SSH, SOL, Serial or USB KVM (libusb is built in on macOS). Java 8 (downloaded for you) for the Java console. | A browser | A Java runtime, and Rosetta 2 on Apple Silicon | A VNC client |

### Intel AMT

The usual tool for an Intel AMT (vPro) machine is MeshCommander. Version 0.9.5-a was used for comparison: a Node.js web
console you open in a browser, which Bobcat's AMT protocol work follows. "Not on the test device" means it was not found on
the AMT 12 device used for testing. The device's own VNC port could not be enabled there, and ipmitool's SOL did not work.
Rows marked *untested* are written and build, but have not been run against a device.

| | Bobcat | MeshCommander | ipmitool | Stock VNC client |
|---|---|---|---|---|
| Graphical KVM | Yes: in the app (canvas, with keyboard and mouse), or bridged to a local port for any VNC viewer | Yes, in its browser page | No | Only through Bobcat's bridge (the device's own port 5900 could not be enabled on the test device) |
| Serial over LAN | Yes: `--console sol`, app entry "AMT SOL" | Yes | Does not work with AMT on the test device | No |
| Power actions | `--power` and the app's Power buttons (status works; the changes are *untested*) | Yes | Not tried | No |
| Boot source (PXE, disk, CD, BIOS setup) | `--boot` and the app's Next start (`status` works; the overrides are *untested*) | Yes | Not tried | No |
| IDE-R (virtual media) | `--ider-cd` and `--ider-floppy` (command line), and a Mount row in the app (ISO only, plus "Mount and boot"). Read-only. An ISO mounts on the host, and booting from it works (CLI). | Yes (CD/DVD and floppy images) | No | No |
| TLS | Yes, automatic when the device has it. Certificate pinned on first use. | Yes (an option per connection) | n/a | n/a |
| Paste, text size, on-screen keyboard in the KVM | The same controls as the VNC console (paste and copy not yet tried on AMT) | Not checked | n/a | Client-dependent |
| Password in the OS keychain | Yes (Remember) | Not checked | No | Client-dependent |
| Screen as **text** in a terminal | Yes: `--amt --console vnc` (not yet tried) | No | No | No |
| Needs | Nothing extra | Node.js and a browser | ipmitool | A VNC client |

## Building installers

```
./build.sh --target mac                    # dist/bobcat_<version>_<arch>.dmg and dist/bobcat-cli-<version>-mac
./build.sh --target mac --arch universal   # or arm64 / x64
./build.sh --target linux                  # the distribution's own package (.deb on Debian and Ubuntu, .rpm on RHEL, Fedora, Alma, Rocky and SUSE, else .AppImage); build on Linux
./build.sh --target linux --package rpm    # or deb, appimage, all, or a list such as deb,rpm (rpm needs rpmbuild)
./build.sh --target linux --docker         # Linux packages in a Docker container (docker/linux/Dockerfile, Ubuntu 24.04), e.g. on a Mac; --arch x64 (default) or arm64
./build.sh --target deb                    # shortcut for --target linux --package deb (also --target rpm)
./build.sh --target windows --docker       # cross-compiled in a Linux container (docker/windows/Dockerfile, MinGW); the default on a Mac
./build.sh --target windows                # NSIS setup.exe and bobcat-cli.exe: natively on Windows (Git Bash); on Linux in a Windows 11 VM (run `python3 windows/vm.py up` first; needs docker and /dev/kvm)
```

Each target must be built on its own platform. Needs the Rust toolchain, `cargo install tauri-cli --version '^2'`, and
`perl` for the bundled OpenSSL. The Windows build has no console modes (`--console`) in `bobcat-cli` for now (see Known issues).

### Releasing

`./build.sh --release` (with or without a `--target`) tags the commit `v<version>`, pushes the tag and creates the GitHub
release with the installers in `dist/` for that version. It needs `gh`, logged in, and the notes come from `CHANGELOG.md`.
Run it on each platform's machine to add that platform's files to the same release. It never commits, so commit and push
first. `--draft` makes a draft release, `--dry-run` shows what it would do, and `--yes` skips the question.
`./build.sh --delete-release [<version>]` deletes that release (default: the current version) and its tag after asking.
`--keep-tag` keeps the tag, `--yes` skips the question, and `--dry-run` only prints.

### Building on GitHub (`--ci`)

`--ci` builds on GitHub's runners instead of this machine. It starts `.github/workflows/build.yml` for the current branch,
waits for it, and downloads the files it built into `dist/`. The branch must be pushed and clean (GitHub builds the pushed
commit).

```
./build.sh --target windows --ci                # the Windows installer and bobcat-cli.exe
./build.sh --target mac --ci --arch arm64       # the macOS files (signed and notarized when the secrets are set)
./build.sh --target deb --ci                    # the Linux package
./build.sh --ci                                 # all three platforms
./build.sh --ci --release                       # all three, then publish the release (only with all three)
./build.sh --target windows --ci --dry-run      # prints the gh command and starts nothing
```

It needs `gh`, logged in, and the workflow on GitHub with its `platforms` input (commit and push the workflow first).

### Checks

`cargo test` runs `tests/credentials.rs`, which runs `tests/credentials.sh`: it fails when a file of the repository holds a
private key, an access token or a password with a value. The same script runs in the GitHub workflow and before
`build.sh --release`, which refuses to publish while it fails. Run it by hand with `tests/credentials.sh`.

### GitHub Actions

`.github/workflows/build.yml` builds the installers on GitHub's runners: Linux (deb, rpm and AppImage), macOS (the
universal `.dmg` and `bobcat-cli`, signed and notarized when the secrets are set) and Windows (the NSIS installer and
`bobcat-cli.exe`). Start it from the Actions tab, Run workflow. The files of each build are kept as artifacts of the run.

Tick **release** to publish as well: the release job tags the commit `v<version>` and creates or updates the GitHub release,
with `./build.sh --release --yes`. It runs only when all three builds succeed, and the same checks apply as for a release
made by hand (the branch must be pushed and the tree clean). The workflow file lists the secrets and variables the macOS
build uses (the Developer ID certificate, the notary key and the signing identity). Without them the macOS build is unsigned.

### macOS app and command line

![The macOS installer: drag bobcat to Applications](docs/img/installer-dmg.png)

*The macOS installer (`bobcat_<version>_<arch>.dmg`): drag bobcat onto Applications.*

The macOS app and `bobcat-cli` are signed with a Developer ID certificate and notarized when `build.sh` has the notary
credentials (`--notarize`, the default). `--nonotarize` signs without notarizing. With no certificate, the build is
unsigned, and on first launch you right-click the app and choose Open (or run
`xattr -dr com.apple.quarantine /Applications/bobcat.app`).

- **Certificate:** a Developer ID Application certificate in the login keychain. The build signs with it when there is
  exactly one. `APPLE_SIGNING_IDENTITY` picks one.
- **Notary credentials:** from the environment, or from `~/.config/bobcat/notary.env` (or the file `BOBCAT_NOTARY_ENV`
  names). Use either `APPLE_API_KEY`, `APPLE_API_ISSUER` and `APPLE_API_KEY_PATH` (an App Store Connect key), or `APPLE_ID`,
  `APPLE_PASSWORD` (an app-specific password) and `APPLE_TEAM_ID`. Notarizing needs an Apple Developer Program membership.
- **What gets notarized:** the app and then the disk image, and the ticket is stapled to the disk image. The command-line
  binary is signed and notarized the same way, but a bare binary cannot be stapled. Gatekeeper therefore checks it online
  the first time it runs.
- **Local Network:** the first connection from the built app asks for Local Network access. Allow it (System Settings >
  Privacy & Security > Local Network). Otherwise connections fail with "No route to host".

## Files and variables

| Path or variable | What it holds |
|---|---|
| `~/.config/bobcat/known_certs.json` | Pinned TLS certificates and SSH host keys (both programs). |
| `~/.cache/bobcat/glyphs.json` | Learned character table for `--console vnc`. |
| `~/.config/bobcat/notary.env` | Notary credentials for signed builds (see macOS app and command line). |
| `BOBCAT_*` | `PASS`, `VNC_PASS`, `USER`, `PROTOCOL`, `TLS`, `AUTOCONNECT`, `ENCODING`, `ONCE`, `DUMP`, `DEBUG` (`1`, or `2` for bytes). Also `BOBCAT_JAVA`, `BOBCAT_JAVA_DOCK`, `BOBCAT_JAVA_VM`, `BOBCAT_KVM_FPGA` and `BOBCAT_NOTARY_ENV`. |

This project used to be called dracon. The old `~/.config/dracon-gui` and `~/.cache/dracon-cli` files are still read, and
copied to the new locations. The old `DRACON_*` environment variables are no longer used, only `BOBCAT_*`.

## Known issues

### Windows: no console modes yet

The Windows build does not support the console modes at the moment. `bobcat-cli --console vnc|sol|ssh` needs a Unix
terminal (raw mode, `poll`) and stops with an error on Windows. The other options (`--info`, `--enable` and `--disable`,
`--disconnect`, `--check`, and the AMT power, boot and IDE-R options) are not affected. For consoles on Windows, use the
GUI (`bobcat`). The Windows installer is built in a Windows 11 virtual machine (see Building installers) and has not been
run on Windows yet, so the GUI there is untested. The HTML5 console opens in a separate window, and the Java console is
not docked.

### Java console: keyboard library warning (macOS)

The Java viewer shows this warning when it starts:

> The Native library for keyboard and mouse support failed to load!
> To pass all keystrokes to the managed system, the
> Virtual Console application requires direct access to your keyboard. You can enable this in System Preferences -> Universal Access and select "Enable access for assistive devices" option.
> If this option is not enabled, the typed characters are passed to the managed system, but not all keyboard functions will work properly, and Single Cursor mode cannot be enabled.

Typed text still reaches the server. Bobcat cannot set the option itself. On current macOS it is the Accessibility
permission (System Settings > Privacy & Security > Accessibility), which only the user can grant. Granting it to Bobcat
removes the warning (confirmed on macOS). The viewer has no clipboard paste of its own. On macOS, Bobcat's Paste types
into it with the same permission.

## License

Licensed under CC BY-NC-SA 4.0. See [LICENSE.md](LICENSE.md).

## Help Support Development

If you find this software useful and would like to support its development, please consider buying me a coffee:

https://ko-fi.com/richardatlateralblast

## Third-party

`gui/ui/vendor/` contains xterm.js 5.5.0 and its fit addon (MIT licence, see `gui/ui/vendor/xterm-LICENSE`).

Bobcat icon: <a href="https://www.flaticon.com/free-icons/workplace" title="workplace icons">Workplace icons created by MEDZ - Flaticon</a>
