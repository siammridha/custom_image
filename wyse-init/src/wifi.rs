//! The Orange Pi's Wi-Fi (`wyse-init run wifi`): keeps wpa_supplicant and
//! udhcpc running on wlan0. When the device can't connect, it makes its own
//! Wi-Fi network (ap0) with a page (portal.rs) to choose another one, as
//! balena's wifi-connect does. wlan0 keeps working next to it: the page stays
//! open while the device tries the chosen network, and says if it worked.
//!   - the known network is the one chosen on a page (/data/wifi.conf). The image
//!     has none, only the country (/etc/wpa_supplicant.conf). In setup it is not
//!     tried; a restart of the device does that.
//!   - setup also starts when the Wi-Fi is lost, and after "Reset Wi-Fi"
//!   - the printer's web page has a "Network" page (portal.rs), which comes
//!     from here through a socket. Its "Change Wi-Fi" needs no setup network:
//!     the device tries the new one and goes back to the old one if it fails
//!   - the password of the device's own network is in the image
//!     (/etc/wyse/wifi-setup.key); without it there is no setup network
//! When the Wi-Fi chip restarts by itself, its driver makes a new wlan0: the
//! programs are then started again, but not in setup.
use crate::portal::{self, Choice, Page};
use crate::{config, net, sys};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::FromRawFd;
use std::os::raw::{c_int, c_ulong};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const WLAN: &str = "wlan0";
/// The interface of the device's own network, there only in setup.
const AP: &str = "ap0";
/// Name and address of the device's own network.
pub const SETUP_SSID: &str = "EPSON-L130-Setup";
pub const SETUP_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// There from the start of the setup network until Wi-Fi is connected again.
/// Holds the uptime at which the page was last used (guard.rs: no reboot
/// while someone uses it). While it is there, both lights blink (service.rs).
pub const SETUP: &str = "/run/wifi-setup";

/// Where the print server gets the "Network" page.
pub const SOCKET: &str = "/run/network-page";

const IMAGE_CONF: &str = "/etc/wpa_supplicant.conf";
const SAVED_CONF: &str = "/data/wifi.conf";
const KEY: &str = "/etc/wyse/wifi-setup.key";
const CONF: &str = "/run/wifi.conf";
const AP_CONF: &str = "/run/wifi-ap.conf";
const CTRL: &str = "/run/wpa";
/// To add and remove interfaces.
const GLOBAL_CTRL: &str = "/run/wpa-global";
const JOBS: &str = "/data/printer";

/// Longest time to connect, then to get an address. Most failures are known
/// sooner, from wpa_supplicant's events.
const JOIN: Duration = Duration::from_secs(45);
const LEASE: Duration = Duration::from_secs(25);
/// The setup network goes off this long after a phone has got the page that
/// says "connected", or if none asks for it.
const SHOW: Duration = Duration::from_secs(3);
const SHOW_MAX: Duration = Duration::from_secs(10);

pub fn main() -> ! {
    sys::log_open(c"wifi");
    sys::nice(-10);
    let key = sys::read_trim(KEY);
    let page = Arc::new(Page::default());
    let device = Arc::new(Page::for_device(!key.is_empty()));
    portal::serve_device(&device);
    // Left over from a run that ended in setup.
    let _ = fs::remove_file(SETUP);
    let mut wlan = Wlan::start(known_conf());
    loop {
        if known() || key.is_empty() {
            stay_connected(&mut wlan, &device, &key);
        }
        sys::log(&format!("no Wi-Fi: starting the setup network {SETUP_SSID}"));
        sys::put(SETUP, "0");
        setup(&mut wlan, &page, &device, &key);
    }
}

/// The country and the chosen network.
fn known_conf() -> String {
    country() + &fs::read_to_string(SAVED_CONF).unwrap_or_default()
}

fn known() -> bool {
    known_conf().contains("network={")
}

/// Keep the Wi-Fi running. Returns when the known network doesn't work, or
/// after "Reset Wi-Fi".
fn stay_connected(wlan: &mut Wlan, page: &Page, key: &str) {
    let mut attempt = Attempt::new();
    loop {
        if wlan.check() {
            attempt = Attempt::new();
        }
        let failed = attempt.failed();
        if page.take_forget() {
            sys::log("\"Reset Wi-Fi\" pressed on the printer's page");
            match forget() {
                Ok(()) => {
                    sys::sleep(1); // the browser gets its answer first
                    return;
                }
                Err(e) => sys::log(&format!("{SAVED_CONF}: {e}")),
            }
        }
        if page.take_scan() {
            list_networks(page);
        }
        if let Some(choice) = page.take_choice() {
            sys::sleep(1); // the browser gets its answer first
            let result = try_network(wlan, &choice, true);
            page.set_result(result.map_err(String::from));
            wlan.conf = known_conf();
            attempt = Attempt::new();
            continue;
        }
        if connected() {
            attempt.reset();
            if fs::remove_file(SETUP).is_ok() {
                sys::log("Wi-Fi connected: setup network off");
            }
        } else if let Some(e) = failed.filter(|_| !key.is_empty()) {
            sys::log(&format!("known network: {e}"));
            return;
        }
    }
}

/// Follows wpa_supplicant's events while it connects.
struct Attempt {
    events: Option<Ctrl>,
    start: Instant,
    not_found: u32,
    found: bool,
}

impl Attempt {
    fn new() -> Attempt {
        let events = command(&wlan_ctrl(), "ATTACH");
        Attempt { events, start: Instant::now(), not_found: 0, found: false }
    }

    fn reset(&mut self) {
        self.start = Instant::now();
        self.not_found = 0;
        self.found = false;
    }

    /// Wait for the next event, for a second at most. Some: it does not work,
    /// and why.
    fn failed(&mut self) -> Option<&'static str> {
        let Some(events) = &self.events else {
            sys::sleep(1);
            self.events = command(&wlan_ctrl(), "ATTACH");
            return (self.start.elapsed() > JOIN).then_some("Wi-Fi does not work. Restart the printer's small box");
        };
        let e = events.event().unwrap_or_default();
        self.found |= e.contains("Trying to associate") || e.contains("Associated with");
        // One search can miss a network.
        self.not_found += u32::from(e.contains("CTRL-EVENT-NETWORK-NOT-FOUND"));
        if e.contains("reason=WRONG_KEY") {
            Some("wrong password")
        } else if self.start.elapsed() > JOIN && self.found {
            Some("could not connect. Check the password, or move the printer closer to the router")
        } else if self.start.elapsed() > JOIN || (self.not_found >= 2 && !self.found) {
            Some("not found. Is it in range, and is the name right?")
        } else {
            None
        }
    }
}

/// The setup network with its page, until the device is connected to a chosen
/// network. The printer's "Network" page (LAN port, VPNs) works too.
fn setup(wlan: &mut Wlan, page: &Arc<Page>, device: &Page, key: &str) {
    page.reset();
    device.reset();
    wlan.setup_on(key);
    list_networks(page);
    let done = AtomicBool::new(false);
    let done = &done;
    std::thread::scope(|threads| {
        // The page answers while the device connects.
        threads.spawn(move || {
            let mut listener: Option<TcpListener> = None;
            let mut last_try = None::<Instant>;
            while !done.load(Ordering::SeqCst) {
                if let Some(l) = &listener {
                    while let Ok((stream, peer)) = l.accept() {
                        portal::answer(page, stream, peer);
                    }
                } else if last_try.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                    last_try = Some(Instant::now());
                    listener = listen(SETUP_IP, 80).ok().filter(|l| l.set_nonblocking(true).is_ok());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        loop {
            device.take_forget(); // nothing to reset
            if device.take_scan() {
                list_networks(device);
            }
            let from = [page, device].into_iter().find_map(|p| Some((p, p.take_choice()?)));
            let Some((from, choice)) = from else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let result = try_network(wlan, &choice, false);
            if result.is_ok() {
                from.set_result(Ok(()));
                let start = Instant::now();
                while start.elapsed() < SHOW_MAX && !from.success_seen(SHOW) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                break;
            }
            from.set_result(result.map_err(String::from));
            list_networks(from);
        }
        done.store(true, Ordering::SeqCst);
    });
    wlan.setup_off();
}

/// A listener on one address. The print server has the port on all the others:
/// both set SO_REUSEPORT, and Linux gives a connection to the one with the exact
/// address. std can't set it before bind.
fn listen(ip: Ipv4Addr, port: u16) -> io::Result<TcpListener> {
    let check = |r: i32| if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) };
    // struct sockaddr_in: family, port, address, padding.
    let mut addr = [0u8; 16];
    addr[..2].copy_from_slice(&2u16.to_ne_bytes()); // AF_INET
    addr[2..4].copy_from_slice(&port.to_be_bytes());
    addr[4..8].copy_from_slice(&ip.octets());
    unsafe {
        let fd = check(socket(2, 1 | 0o2000000, 0))?; // SOCK_STREAM, SOCK_CLOEXEC
        let listener = TcpListener::from_raw_fd(fd);
        for option in [2, 15] {
            check(setsockopt(fd, 1, option, &1, 4))?; // SO_REUSEADDR, SO_REUSEPORT
        }
        check(bind(fd, addr.as_ptr(), 16))?;
        check(c_listen(fd, 128))?;
        Ok(listener)
    }
}

extern "C" {
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn setsockopt(fd: i32, level: i32, name: i32, value: *const i32, len: u32) -> i32;
    fn bind(fd: i32, addr: *const u8, len: u32) -> i32;
    #[link_name = "listen"]
    fn c_listen(fd: i32, backlog: i32) -> i32;
}

/// Connect to a network chosen on a page, and keep it if it works.
fn try_network(wlan: &mut Wlan, choice: &Choice, go_back: bool) -> Result<(), &'static str> {
    let result = join(wlan, choice, go_back);
    let text = result.as_ref().map_or_else(|e| *e, |()| "connected");
    sys::log(&format!("\"{}\", chosen on the page: {text}", choice.name()));
    if result.is_ok() {
        if let Err(e) = save(&network(choice)) {
            sys::log(&format!("{SAVED_CONF}: {e}"));
        }
    }
    result
}

/// Connect to the chosen network only. If it fails: back to the known
/// one, or (in setup, where the setup network stays on) to none.
fn join(wlan: &mut Wlan, choice: &Choice, go_back: bool) -> Result<(), &'static str> {
    // Before it connects, so that no event is missed.
    let mut attempt = Attempt::new();
    // The network is given with commands. With RECONFIGURE, wpa_supplicant
    // 2.12 keeps a pointer to the old network (last_ssid) and can crash.
    let id = attempt.events.as_ref().and_then(|c| c.request("ADD_NETWORK").ok()).unwrap_or_default();
    let id = id.trim();
    for (name, value) in fields(choice) {
        command(&wlan_ctrl(), &format!("SET_NETWORK {id} {name} {value}"));
    }
    wlan.leave();
    command(&wlan_ctrl(), &format!("SELECT_NETWORK {id}"));
    let result = loop {
        if connected() {
            break wlan.get_address();
        }
        if let Some(e) = attempt.failed() {
            break Err(e);
        }
    };
    match result {
        Ok(()) => forget_others(id),
        Err(_) if go_back => wlan.go_back(id),
        Err(_) => wlan.disconnect(),
    }
    result
}

/// wpa_supplicant keeps only this network, so that it can't go to an older one.
fn forget_others(id: &str) {
    let list = Ctrl::open(&wlan_ctrl()).and_then(|c| c.request("LIST_NETWORKS")).unwrap_or_default();
    for other in list.lines().skip(1).filter_map(|l| l.split('\t').next()).filter(|o| *o != id) {
        command(&wlan_ctrl(), &format!("REMOVE_NETWORK {other}"));
    }
}

fn list_networks(page: &Page) {
    let list = scan().unwrap_or_else(|e| {
        sys::log(&format!("scan: {e}"));
        Vec::new()
    });
    page.set_networks(list);
}

/// The networks in range, strongest first.
fn scan() -> io::Result<Vec<Network>> {
    let ctrl = Ctrl::open(&wlan_ctrl())?;
    ctrl.request("ATTACH")?;
    ctrl.request("SCAN")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        if ctrl.event().is_some_and(|e| e.contains("CTRL-EVENT-SCAN-RESULTS")) {
            break;
        }
    }
    Ok(networks(&ctrl.request("SCAN_RESULTS")?))
}

/// One line of a reply that has "name=value" lines.
fn value(cmd: &str, name: &str) -> Option<String> {
    let reply = Ctrl::open(&wlan_ctrl()).and_then(|c| c.request(cmd)).ok()?;
    reply.lines().find_map(|l| Some(l.strip_prefix(name)?.strip_prefix('=')?.to_string()))
}

/// The name of the network wlan0 is on.
pub fn current() -> Option<Vec<u8>> {
    if !connected() {
        return None;
    }
    value("STATUS", "ssid").map(|s| unescape(&s))
}

/// In dBm.
pub fn signal() -> Option<i32> {
    value("SIGNAL_POLL", "RSSI")?.parse().ok()
}

/// The signal as 1 to 4 bars.
pub fn bars(dbm: i32) -> usize {
    1 + [-75, -67, -55].iter().filter(|&&s| dbm >= s).count()
}

/// Empty: there is no such interface.
fn operstate(name: &str) -> String {
    sys::read_trim(&format!("/sys/class/net/{name}/operstate"))
}

pub fn connected() -> bool {
    operstate(WLAN) == "up"
}

/// wlan0 has a route: it got an address.
pub fn has_address() -> bool {
    has_route(&fs::read_to_string("/proc/net/route").unwrap_or_default())
}

fn has_route(routes: &str) -> bool {
    routes.lines().any(|l| l.split_whitespace().next() == Some(WLAN))
}

/// Nothing to print: the print server's folder has only its job counter.
pub fn no_jobs() -> bool {
    fs::read_dir(JOBS).map_or(true, |d| d.flatten().all(|f| f.file_name() == "last-id"))
}

fn index() -> String {
    sys::read_trim(&format!("/sys/class/net/{WLAN}/ifindex"))
}

// The configuration (wpa_supplicant.conf)

/// The image's file: the country.
fn country() -> String {
    fs::read_to_string(IMAGE_CONF).unwrap_or_default()
}

/// The name in hex: it can have any character. portal.rs checks the password.
fn fields(c: &Choice) -> Vec<(&'static str, String)> {
    let ssid = c.ssid.iter().map(|b| format!("{b:02x}")).collect();
    let mut f = vec![("ssid", ssid), ("scan_ssid", "1".into())];
    if c.password.is_empty() {
        f.push(("key_mgmt", "NONE".into()));
    } else {
        f.push(("key_mgmt", "WPA-PSK".into()));
        f.push(("psk", format!("\"{}\"", c.password)));
    }
    f
}

/// For the file.
fn network(c: &Choice) -> String {
    let lines: String = fields(c).iter().map(|(name, value)| format!("\t{name}={value}\n")).collect();
    format!("network={{\n{lines}}}\n")
}

/// The device's own network: WPA2, channel 6.
fn setup_network(key: &str) -> String {
    format!(
        "network={{\n\tssid=\"{SETUP_SSID}\"\n\tmode=2\n\tfrequency=2437\n\tkey_mgmt=WPA-PSK\n\t\
         proto=RSN\n\tpairwise=CCMP\n\tpsk=\"{key}\"\n}}\n"
    )
}

/// A file only root can read.
fn write_private(path: &str, text: &str) -> io::Result<()> {
    let _ = fs::remove_file(path);
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

/// Complete or not at all, also when the power is cut.
fn save(conf: &str) -> io::Result<()> {
    let new = format!("{SAVED_CONF}.new");
    write_private(&new, conf)?;
    fs::rename(&new, SAVED_CONF)?;
    fs::File::open("/data")?.sync_all()
}

fn forget() -> io::Result<()> {
    fs::remove_file(SAVED_CONF)?;
    fs::File::open("/data")?.sync_all()
}

// The programs

extern "C" {
    fn prctl(op: c_int, ...) -> c_int;
}

/// A program that ends with this one.
struct Program(Child);

impl Program {
    fn start(prog: &str, args: &[&str]) -> Option<Program> {
        let mut c = Command::new(prog);
        c.args(args).stdin(Stdio::null());
        // SAFETY: only a system call between fork and exec.
        unsafe {
            c.pre_exec(|| {
                const PR_SET_PDEATHSIG: c_int = 1;
                prctl(PR_SET_PDEATHSIG, sys::SIGTERM as c_ulong);
                Ok(())
            })
        };
        c.spawn().map(Program).map_err(|e| sys::log(&format!("{prog}: {e}"))).ok()
    }

    fn ended(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        if self.ended() {
            return;
        }
        sys::kill(self.0.id() as i32, sys::SIGTERM);
        for _ in 0..50 {
            if self.ended() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wlan_ctrl() -> String {
    format!("{CTRL}/{WLAN}")
}

/// The file for wpa_supplicant.
fn conf_file(path: &str, networks: &str) {
    if let Err(e) = write_private(path, &format!("ctrl_interface={CTRL}\n{networks}")) {
        sys::log(&format!("{path}: {e}"));
    }
}

/// Send one command to wpa_supplicant, which may have just been started. The
/// open socket if it worked.
fn command(ctrl: &str, cmd: &str) -> Option<Ctrl> {
    let start = Instant::now();
    let socket = loop {
        match Ctrl::open(ctrl) {
            Err(_) if start.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(50)),
            c => break c,
        }
    };
    let reply = socket.and_then(|c| c.request(cmd).map(|r| (c, r)));
    let error = match reply {
        Ok((c, r)) if !r.starts_with("FAIL") => return Some(c),
        Ok(_) => "failed".to_string(),
        Err(e) => e.to_string(),
    };
    // Without the values: one can be a password.
    let name: Vec<&str> = cmd.split_whitespace().take(3).collect();
    sys::log(&format!("wpa_supplicant: {}: {error}", name.join(" ")));
    None
}

/// wlan0 and the programs that run on it: wpa_supplicant and udhcpc. In setup
/// also ap0 with the setup network: the same wpa_supplicant, udhcpd
/// (addresses) and dnsd (every name is this device, so that phones open the
/// page).
struct Wlan {
    conf: String,
    index: String,
    wpa: Option<Program>,
    dhcp: Option<Program>,
    setup: Vec<Option<Program>>,
}

impl Wlan {
    fn start(conf: String) -> Wlan {
        let mut w = Wlan { conf, index: String::new(), wpa: None, dhcp: None, setup: Vec::new() };
        w.up();
        w
    }

    fn up(&mut self) {
        // wlan0 is there some seconds after its driver is loaded.
        while index().is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.index = index();
        conf_file(CONF, &self.conf);
        let args = ["-D", "nl80211", "-i", WLAN, "-c", CONF, "-g", GLOBAL_CTRL];
        self.wpa = Program::start("wpa_supplicant", &args);
        if let Err(e) = net::link_up(WLAN) {
            sys::log(&format!("{WLAN}: {e}"));
        }
        self.start_dhcp();
    }

    fn down(&mut self) {
        self.stop_dhcp();
        self.wpa = None;
        // So that operstate is not still "up" for the next connection.
        let _ = net::link_down(WLAN);
    }

    fn start_dhcp(&mut self) {
        self.stop_dhcp();
        // As in boot.rs, but stays in the foreground. -A 5: until Wi-Fi
        // is connected, try again every 5 s (default 20).
        let host = config::dhcp_host();
        let args = ["-f", "-S", "-A", "5", "-O", "ntpsrv", "-x", &host, "-i", WLAN];
        self.dhcp = Program::start("udhcpc", &args);
    }

    fn stop_dhcp(&mut self) {
        self.dhcp = None;
        let _ = net::set_addr(WLAN, Ipv4Addr::UNSPECIFIED, None, None);
    }

    fn get_address(&mut self) -> Result<(), &'static str> {
        self.start_dhcp();
        let start = Instant::now();
        while !has_address() {
            if start.elapsed() > LEASE {
                return Err("connected, but the router gave no address");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// wlan0 leaves its network and forgets all of them.
    fn disconnect(&mut self) {
        self.stop_dhcp();
        command(&wlan_ctrl(), "REMOVE_NETWORK all");
        command(&wlan_ctrl(), "BSSID_IGNORE clear");
        wait_disconnected();
    }

    /// wlan0 leaves its network but keeps the list. Without this, operstate
    /// could still be "up" from the old network when the new one is tried.
    fn leave(&mut self) {
        if connected() {
            self.stop_dhcp();
            command(&wlan_ctrl(), "DISCONNECT");
            wait_disconnected();
        }
    }

    /// Forget the network that did not work, and use the others again.
    fn go_back(&mut self, id: &str) {
        self.stop_dhcp();
        command(&wlan_ctrl(), &format!("REMOVE_NETWORK {id}"));
        command(&wlan_ctrl(), "BSSID_IGNORE clear");
        wait_disconnected();
        command(&wlan_ctrl(), "ENABLE_NETWORK all");
        command(&wlan_ctrl(), "RECONNECT");
        self.start_dhcp();
    }

    fn setup_on(&mut self, key: &str) {
        self.disconnect();
        conf_file(AP_CONF, &format!("{}{}", country(), setup_network(key)));
        // Still there if wpa_supplicant ended by itself.
        let create = if operstate(AP).is_empty() { "\t\t\tcreate\tap" } else { "" };
        command(GLOBAL_CTRL, &format!("INTERFACE_ADD {AP}\t{AP_CONF}\tnl80211\t{CTRL}{create}"));
        for _ in 0..100 {
            if operstate(AP) == "up" {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mask = Some(Ipv4Addr::new(255, 255, 255, 0));
        if let Err(e) = net::set_addr(AP, SETUP_IP, None, mask).and_then(|()| net::link_up(AP)) {
            sys::log(&format!("{AP}: {e}"));
        }
        sys::put("/run/udhcpd.conf", &udhcpd_conf());
        sys::put("/run/dnsd.conf", &format!("* {SETUP_IP}\n"));
        let ip = SETUP_IP.to_string();
        self.setup.push(Program::start("udhcpd", &["-f", "/run/udhcpd.conf"]));
        self.setup.push(Program::start("dnsd", &["-c", "/run/dnsd.conf", "-i", &ip]));
    }

    /// wlan0 stays connected.
    fn setup_off(&mut self) {
        self.setup.clear();
        command(GLOBAL_CTRL, &format!("INTERFACE_REMOVE {AP}"));
        self.conf = known_conf();
    }

    /// Start both again if one has ended or wlan0 is a new one.
    fn check(&mut self) -> bool {
        let ended = [&mut self.wpa, &mut self.dhcp].into_iter().any(|p| p.as_mut().is_none_or(Program::ended));
        let now = index();
        if !ended && now == self.index {
            return false;
        }
        sys::log(if ended { "a Wi-Fi program ended: starting again" } else { "the Wi-Fi chip restarted: starting again" });
        self.down();
        sys::sleep(2);
        self.up();
        true
    }
}

fn wait_disconnected() {
    for _ in 0..30 {
        if !connected() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn udhcpd_conf() -> String {
    let [a, b, c, _] = SETUP_IP.octets();
    format!(
        "start {a}.{b}.{c}.10\nend {a}.{b}.{c}.50\ninterface {AP}\nlease_file /run/udhcpd.leases\n\
         pidfile /run/udhcpd.pid\noption subnet 255.255.255.0\noption router {SETUP_IP}\n\
         option dns {SETUP_IP}\noption lease 600\n"
    )
}

// wpa_supplicant's control socket (src/common/wpa_ctrl.c)

struct Ctrl {
    sock: UnixDatagram,
    path: String,
}

impl Ctrl {
    fn open(to: &str) -> io::Result<Ctrl> {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let path = format!("/run/wpa_ctrl_{}_{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let _ = fs::remove_file(&path);
        let c = Ctrl { sock: UnixDatagram::bind(&path)?, path };
        c.sock.connect(to)?;
        c.sock.set_read_timeout(Some(Duration::from_secs(1)))?;
        c.sock.set_write_timeout(Some(Duration::from_secs(1)))?;
        Ok(c)
    }

    fn receive(&self) -> io::Result<String> {
        let mut buf = vec![0; 16384];
        let n = self.sock.recv(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    /// Send a command; its reply. Events that come in between are skipped.
    fn request(&self, cmd: &str) -> io::Result<String> {
        self.sock.send(cmd.as_bytes())?;
        let start = Instant::now();
        loop {
            match self.receive() {
                Ok(r) if !r.starts_with('<') => return Ok(r),
                Err(e) if start.elapsed() > Duration::from_secs(5) => return Err(e),
                _ => {}
            }
        }
    }

    /// The next event ("<3>CTRL-EVENT-..."), if one comes within a second.
    fn event(&self) -> Option<String> {
        self.receive().ok()
    }
}

impl Drop for Ctrl {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Security {
    Open,
    Password,
    /// Company logins (802.1X), WEP, WPA3 only.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub ssid: Vec<u8>,
    pub signal: i32,
    pub security: Security,
    /// Its name, for people: WPA2.
    pub kind: &'static str,
}

/// SCAN_RESULTS: a line with the column names, then "bssid, frequency,
/// signal, flags, name", with tabs between them. One entry per name.
fn networks(reply: &str) -> Vec<Network> {
    let mut list: Vec<Network> = Vec::new();
    for l in reply.lines().skip(1) {
        let f: Vec<&str> = l.splitn(5, '\t').collect();
        let [_, _, signal, flags, name] = f[..] else { continue };
        let ssid = unescape(name);
        if ssid.iter().all(|&b| b == 0) || ssid == SETUP_SSID.as_bytes() {
            continue; // hidden, or our own
        }
        let security = if flags.contains("PSK") {
            Security::Password
        } else if ["WPA", "RSN", "WEP", "OWE", "SAE"].iter().any(|s| flags.contains(s)) {
            Security::Unsupported
        } else {
            Security::Open
        };
        list.push(Network { ssid, signal: signal.parse().unwrap_or(-100), security, kind: kind(flags) });
    }
    list.sort_by_key(|n| -n.signal);
    let mut seen = std::collections::HashSet::new();
    list.retain(|n| seen.insert(n.ssid.clone()));
    list
}

/// From flags like [WPA-PSK-TKIP][WPA2-PSK+SAE-CCMP].
fn kind(flags: &str) -> &'static str {
    let has = |s| flags.contains(s);
    match (has("[WPA-"), has("[WPA2-") || has("[RSN-"), has("SAE")) {
        (_, true, true) if has("PSK") => "WPA2/WPA3",
        (_, _, true) => "WPA3",
        (true, true, _) => "WPA/WPA2",
        (_, true, _) => "WPA2",
        (true, ..) => "WPA",
        _ if has("WEP") => "WEP",
        _ => "None",
    }
}

/// printf_decode() in wpa_supplicant's src/utils/common.c.
fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 2;
        match b[i - 1] {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'e' => out.push(0x1b),
            b'x' => {
                if let Some(v) = s.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    out.push(v);
                    i += 2;
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_port_for_two_pages() {
        use std::net::TcpStream;
        let all = listen(Ipv4Addr::UNSPECIFIED, 0).unwrap();
        let port = all.local_addr().unwrap().port();
        let one = listen(Ipv4Addr::new(127, 0, 0, 2), port).unwrap();
        for l in [&all, &one] {
            l.set_nonblocking(true).unwrap();
        }
        for _ in 0..20 {
            let _a = TcpStream::connect(("127.0.0.1", port)).unwrap();
            assert!(all.accept().is_ok() && one.accept().is_err());
            let _b = TcpStream::connect(("127.0.0.2", port)).unwrap();
            assert!(one.accept().is_ok() && all.accept().is_err());
        }
    }

    #[test]
    fn scan_results() {
        let r = "bssid / frequency / signal level / flags / ssid\n\
            00:00:00:00:00:01\t2437\t-70\t[WPA2-PSK-CCMP][ESS]\tHome\n\
            00:00:00:00:00:02\t5180\t-40\t[WPA2-PSK+SAE-CCMP][ESS]\tHome\n\
            00:00:00:00:00:03\t2412\t-50\t[ESS]\tCaf\\xc3\\xa9 \\\"1\\\"\n\
            00:00:00:00:00:04\t2412\t-55\t[WPA2-EAP-CCMP][ESS]\tOffice\n\
            00:00:00:00:00:05\t2412\t-30\t[WPA2-PSK-CCMP][ESS]\t\n\
            00:00:00:00:00:06\t2412\t-30\t[WPA2-PSK-CCMP][ESS]\t\\x00\\x00\n\
            00:00:00:00:00:07\t2412\t-20\t[WPA2-PSK-CCMP][ESS]\tEPSON-L130-Setup\n\
            00:00:00:00:00:08\t2412\t-60\t[WPA2-SAE-CCMP][ESS]\tNew\n";
        let n = |ssid: &str, signal, security, kind| Network { ssid: ssid.into(), signal, security, kind };
        assert_eq!(
            networks(r),
            [
                n("Home", -40, Security::Password, "WPA2/WPA3"),
                n("Café \"1\"", -50, Security::Open, "None"),
                n("Office", -55, Security::Unsupported, "WPA2"),
                n("New", -60, Security::Unsupported, "WPA3"),
            ]
        );
        assert_eq!(networks("FAIL"), []);
        assert_eq!(kind("[WPA-PSK-TKIP][WPA2-PSK-CCMP][ESS]"), "WPA/WPA2");
        assert_eq!(kind("[WPA-PSK-TKIP][ESS]"), "WPA");
    }

    #[test]
    fn network_block() {
        let c = Choice { ssid: b"A\"b".to_vec(), password: "pass word".into() };
        assert_eq!(
            network(&c),
            "network={\n\tssid=412262\n\tscan_ssid=1\n\tkey_mgmt=WPA-PSK\n\tpsk=\"pass word\"\n}\n"
        );
        assert!(network(&Choice { password: String::new(), ..c }).contains("key_mgmt=NONE"));
    }

    #[test]
    fn address() {
        assert!(has_route("Iface\tDestination\nwlan0\t0001A8C0\t0\n"));
        assert!(!has_route("Iface\tDestination\neth0\t0001A8C0\t0\n"));
    }
}
