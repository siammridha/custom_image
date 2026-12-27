//! `wyse-init run <service>`: runs one service in the foreground for init
//! (respawn). When it exits, init starts it again.
//!   - never killed when RAM runs out (oom_score_adj -1000)
//!   - in the vpn cgroup: top priority over the apps (prio.rs)
//! Not so for the apps, and the print server on the Orange Pi (printer,
//! avahi): they are in the apps cgroup.
#[cfg(target_arch = "x86_64")]
use crate::alpine;
use crate::{config, dhcp, guard, prio, sys, update};
#[cfg(target_arch = "aarch64")]
use crate::wifi;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{exit, Command};

pub fn main(name: &str) {
    std::env::set_var("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");

    // Slow down restarts if a service keeps exiting at once.
    sys::sleep(2);
    if !matches!(name, "apps" | "printer" | "avahi") {
        sys::put("/proc/self/oom_score_adj", "-1000");
        prio::join_vpn();
    }
    let _ = sys::stdio_to("/dev/null");
    if config::BOOTLOG {
        let _ = sys::output_to(&format!("/data/log/boot/{name}.log"));
    }

    match name {
        "watchdog" => {
            // Hardware watchdog: if this stops feeding it (system frozen),
            // the hardware resets the device after 60 s (Orange Pi: 16 s).
            if !Path::new("/dev/watchdog").exists() {
                sys::run("modprobe", &["softdog"]);
            }
            if !Path::new("/dev/watchdog").exists() {
                sys::idle();
            }
            // The Orange Pi's chip can wait at most 16 s (sunxi_wdt.c).
            #[cfg(target_arch = "aarch64")]
            start(-20, "watchdog", &["-F", "-T", "16", "-t", "5", "/dev/watchdog"]);
            // Reset after 60 s: the default of both watchdog -T and softdog.
            #[cfg(not(target_arch = "aarch64"))]
            start(-20, "watchdog", &["-F", "-t", "10", "/dev/watchdog"]);
        }
        "netbird" => {
            let _ = fs::create_dir_all("/var/log/netbird");
            // Logs to its default, /var/log/netbird/client.log.
            start(-10, "netbird", &["service", "run"]);
        }
        "tailscaled" => {
            // The socket is the default, /var/run/tailscale/tailscaled.sock
            // (tailscaled makes the folder).
            start(-10, "tailscaled", &["--statedir=/var/lib/tailscale"]);
        }
        "dropbear" => {
            sys::umask(0o077);
            // No password logins: built without them (dropbear-localoptions.h).
            // The host key is baked into the image (scripts/device-keys.sh).
            start(-10, "dropbear", &["-F", "-r", "/etc/wyse/dropbear_host_key"]);
        }
        "ntpd" => {
            // The NTP servers from the DHCP lease (option 42, saved by
            // dhcp.rs, which restarts ntpd when they change), else the pool.
            let list = fs::read_to_string(dhcp::NTP_FILE).unwrap_or_default();
            let mut servers: Vec<&str> = list.split_whitespace().collect();
            if servers.is_empty() {
                servers.push("pool.ntp.org");
            }
            let mut args = vec!["-n"];
            for s in servers {
                args.extend(["-p", s]);
            }
            start(0, "ntpd", &args);
        }
        "vpn-guard" => {
            sys::nice(-10);
            guard::main();
        }
        "update" => update::main(),
        // The Orange Pi (inittab lines added by post-build.sh).
        #[cfg(target_arch = "aarch64")]
        "wifi" => wifi::main(),
        #[cfg(target_arch = "aarch64")]
        "printer" => {
            // The print server (epson-l130). The jobs are on /data,
            // not in RAM. The number is made by post-build-opi-zero3.sh and is
            // also in Avahi's file.
            prio::as_app();
            let uuid = sys::read_trim("/etc/wyse/printer.uuid");
            let mut args = vec!["serve", "631", "/data/printer", "EPSON L130 Series", &uuid];
            // During the Wi-Fi setup, port 80 is for its page (wifi.rs).
            let network = format!("network={}", wifi::SOCKET);
            if !Path::new(wifi::SETUP).exists() {
                args.push("web=80");
                args.push(&network);
            }
            start(0, "l130-app", &args);
        }
        #[cfg(target_arch = "aarch64")]
        "avahi" => {
            // Announces the printer (/etc/avahi/services). It changes to the
            // user avahi by itself.
            prio::as_app();
            start(0, "avahi-daemon", &[]);
        }
        #[cfg(target_arch = "aarch64")]
        "light" => light(),
        #[cfg(target_arch = "x86_64")]
        "apps" => {
            // The Alpine subsystem, which starts the apps (alpine.rs).
            // Started after the VPNs.
            sys::sleep(20);
            alpine::run();
        }
        _ => sys::idle(),
    }
}

/// The Orange Pi's lights show its Wi-Fi, like the two lights of a LAN port:
///   - red blinks: not connected
///   - both blink: the setup network is on
///   - red off, green on: connected; green flickers when data moves
///
/// Until this starts, the kernel blinks red (0004-orangepi-zero3-light.patch).
#[cfg(target_arch = "aarch64")]
fn light() -> ! {
    const RED: &str = "/sys/class/leds/red:power";
    const GREEN: &str = "/sys/class/leds/green:status";
    if !Path::new(RED).exists() {
        sys::idle();
    }
    // "timer" blinks, "none" is off, "netdev" follows an interface
    // (drivers/leds/trigger/ledtrig-netdev.c).
    let set = |led: &str, mode: &str| sys::put(&format!("{led}/trigger"), mode);
    let mut last = None;
    loop {
        let setup = Path::new(wifi::SETUP).exists();
        let up = !setup && wifi::connected() && wifi::has_address();
        if last != Some((setup, up)) {
            set(RED, if up { "none" } else { "timer" });
            set(GREEN, if setup { "timer" } else if up { "netdev" } else { "none" });
            if up {
                sys::put(&format!("{GREEN}/device_name"), wifi::WLAN);
                for on in ["link", "rx", "tx"] {
                    sys::put(&format!("{GREEN}/{on}"), "1");
                }
            }
            last = Some((setup, up));
        }
        sys::sleep(2);
    }
}

/// Replace this process with the service, at the given nice value.
fn start(nice: i32, prog: &str, args: &[&str]) -> ! {
    sys::nice(nice);
    let _ = Command::new(prog).args(args).exec();
    exit(1); // init starts it again
}
