//! The Orange Pi's Wi-Fi (`wyse-init run wifi`): keeps wpa_supplicant and
//! udhcpc running on wlan0. When the device can't connect, it makes its own
//! Wi-Fi network (ap0) with a page (portal.rs) to choose another one, as
//! balena's wifi-connect does. wlan0 keeps working next to it: the page stays
//! open while the device tries the chosen network, and says if it worked.
//!   - known networks: the one chosen on the page (/data/wifi.conf), then the
//!     image's (/etc/wpa_supplicant.conf, from config/network). In setup they
//!     are not tried; a restart of the device does that.
//!   - the password of the device's own network is in the image
//!     (/etc/wyse/wifi-setup.key); without it there is no setup network
//! When the Wi-Fi chip restarts by itself, its driver makes a new wlan0: the
//! programs are then started again, but not in setup.
use crate::portal::{self, Choice, Page};
use crate::{config, net, sys};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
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
/// while someone uses it). While it is there, the print server leaves port
/// 80 to the page and the light blinks (service.rs).
pub const SETUP: &str = "/run/wifi-setup";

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
    // Left over from a run that ended in setup.
    let mut web_off = fs::remove_file(SETUP).is_ok();
    let mut wlan = Wlan::start(known_conf());
    loop {
        if known() || key.is_empty() {
            stay_connected(&mut wlan, &key, &mut web_off);
        }
        sys::log(&format!("no Wi-Fi: starting the setup network {SETUP_SSID}"));
        sys::put(SETUP, "0");
        web_off = true;
        setup(&mut wlan, &page, &key);
    }
}

fn known_conf() -> String {
    [IMAGE_CONF, SAVED_CONF].iter().map(|f| fs::read_to_string(f).unwrap_or_default()).collect()
}

fn known() -> bool {
    known_conf().contains("network={")
}

/// Keep the Wi-Fi running. Returns when the known networks don't work.
fn stay_connected(wlan: &mut Wlan, key: &str, web_off: &mut bool) {
    let mut attempt = Attempt::new();
    loop {
        if wlan.check() {
            attempt = Attempt::new();
        }
        let failed = attempt.failed();
        if connected() {
            attempt.reset();
            if fs::remove_file(SETUP).is_ok() {
                sys::log("Wi-Fi connected: setup network off");
            }
            // The print server gets port 80 back.
            if *web_off && no_jobs() {
                sys::kill_name("l130-app", sys::SIGTERM);
                *web_off = false;
            }
        } else if let Some(e) = failed.filter(|_| !key.is_empty()) {
            sys::log(&format!("known networks: {e}"));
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
/// network.
fn setup(wlan: &mut Wlan, page: &Arc<Page>, key: &str) {
    page.reset();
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
                    listener = TcpListener::bind((SETUP_IP, 80)).ok().filter(|l| l.set_nonblocking(true).is_ok());
                    // The print server has port 80. Started again, it leaves
                    // it free (service.rs). Not during a job.
                    if listener.is_none() && no_jobs() {
                        sys::kill_name("l130-app", sys::SIGTERM);
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        loop {
            let Some(choice) = page.take_choice() else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let result = join(wlan, &choice);
            let text = result.as_ref().map_or_else(|e| *e, |()| "connected");
            sys::log(&format!("\"{}\", chosen on the page: {text}", choice.name()));
            if result.is_ok() {
                if let Err(e) = save(&network(&choice)) {
                    sys::log(&format!("{SAVED_CONF}: {e}"));
                }
                page.set_result(Ok(()));
                let start = Instant::now();
                while start.elapsed() < SHOW_MAX && !page.success_seen(SHOW) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                break;
            }
            page.set_result(result.map_err(String::from));
            list_networks(page);
        }
        done.store(true, Ordering::SeqCst);
    });
    wlan.setup_off();
}

/// Connect to the chosen network only. The setup network stays on.
fn join(wlan: &mut Wlan, choice: &Choice) -> Result<(), &'static str> {
    // Before it connects, so that no event is missed.
    let mut attempt = Attempt::new();
    // The network is given with commands. With RECONFIGURE, wpa_supplicant
    // 2.12 keeps a pointer to the old network (last_ssid) and can crash.
    let id = attempt.events.as_ref().and_then(|c| c.request("ADD_NETWORK").ok()).unwrap_or_default();
    let id = id.trim();
    for (name, value) in fields(choice) {
        command(&wlan_ctrl(), &format!("SET_NETWORK {id} {name} {value}"));
    }
    command(&wlan_ctrl(), &format!("SELECT_NETWORK {id}"));
    let result = loop {
        if connected() {
            break wlan.get_address();
        }
        if let Some(e) = attempt.failed() {
            break Err(e);
        }
    };
    if result.is_err() {
        wlan.disconnect();
    }
    result
}

fn list_networks(page: &Page) {
    match scan() {
        Ok(list) if !list.is_empty() => page.set_networks(list),
        Ok(_) => {}
        Err(e) => sys::log(&format!("scan: {e}")),
    }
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

/// Empty: there is no such interface.
fn operstate(name: &str) -> String {
    sys::read_trim(&format!("/sys/class/net/{name}/operstate"))
}

fn connected() -> bool {
    operstate(WLAN) == "up"
}

/// wlan0 has a route (/proc/net/route): it got an address.
fn has_address(routes: &str) -> bool {
    routes.lines().any(|l| l.split_whitespace().next() == Some(WLAN))
}

/// Nothing to print: the print server's folder has only its job counter.
fn no_jobs() -> bool {
    fs::read_dir(JOBS).map_or(true, |d| d.flatten().all(|f| f.file_name() == "last-id"))
}

fn index() -> String {
    sys::read_trim(&format!("/sys/class/net/{WLAN}/ifindex"))
}

// The configuration (wpa_supplicant.conf)

/// The country line of the image's file.
fn country() -> String {
    let conf = fs::read_to_string(IMAGE_CONF).unwrap_or_default();
    conf.lines().filter(|l| l.starts_with("country=")).map(|l| format!("{l}\n")).collect()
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

/// For the file: before the image's network.
fn network(c: &Choice) -> String {
    let lines: String = fields(c).iter().map(|(name, value)| format!("\t{name}={value}\n")).collect();
    format!("network={{\n{lines}\tpriority=1\n}}\n")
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
        while !has_address(&fs::read_to_string("/proc/net/route").unwrap_or_default()) {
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
        for _ in 0..30 {
            if !connected() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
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
        list.push(Network { ssid, signal: signal.parse().unwrap_or(-100), security });
    }
    list.sort_by_key(|n| -n.signal);
    let mut seen = std::collections::HashSet::new();
    list.retain(|n| seen.insert(n.ssid.clone()));
    list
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
        let n = |ssid: &str, signal, security| Network { ssid: ssid.into(), signal, security };
        assert_eq!(
            networks(r),
            [
                n("Home", -40, Security::Password),
                n("Café \"1\"", -50, Security::Open),
                n("Office", -55, Security::Unsupported),
                n("New", -60, Security::Unsupported),
            ]
        );
        assert_eq!(networks("FAIL"), []);
    }

    #[test]
    fn network_block() {
        let c = Choice { ssid: b"A\"b".to_vec(), password: "pass word".into() };
        assert_eq!(
            network(&c),
            "network={\n\tssid=412262\n\tscan_ssid=1\n\tkey_mgmt=WPA-PSK\n\tpsk=\"pass word\"\n\tpriority=1\n}\n"
        );
        assert!(network(&Choice { password: String::new(), ..c }).contains("key_mgmt=NONE"));
    }

    #[test]
    fn address() {
        assert!(has_address("Iface\tDestination\nwlan0\t0001A8C0\t0\n"));
        assert!(!has_address("Iface\tDestination\neth0\t0001A8C0\t0\n"));
    }
}
