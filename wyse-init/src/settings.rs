//! What the Orange Pi is connected to, for the "Network" page (portal.rs).
use crate::{net, sys, wifi};
use std::fs;
use std::net::Ipv4Addr;

pub const LAN: &str = "eth0";

/// The settings of a connected interface: name and value for each line, the
/// address first. None: not connected.
pub fn of(iface: &str) -> Option<Vec<(&'static str, String)>> {
    let file = |name: &str| sys::read_trim(&format!("/sys/class/net/{iface}/{name}"));
    if file("operstate") != "up" {
        return None;
    }
    let (address, mask) = net::get_addr(iface).ok().filter(|a| !a.0.is_unspecified())?;
    let mut list = vec![("Address", address.to_string()), ("Subnet mask", mask.to_string())];
    let routes = fs::read_to_string("/proc/net/route").unwrap_or_default();
    list.extend(router(&routes, iface).map(|r| ("Router", r.to_string())));
    let dns = dns(&fs::read_to_string("/etc/resolv.conf").unwrap_or_default(), iface);
    if !dns.is_empty() {
        list.push(("DNS server", dns));
    }
    if iface == wifi::WLAN {
        list.extend(wifi::signal().map(|s| ("Signal", signal(s))));
    } else if let Ok(speed @ 1..) = file("speed").parse::<i32>() {
        list.push(("Speed", format!("{speed} Mbit/s")));
    }
    list.push(("MAC address", file("address")));
    Some(list)
}

/// There is such an interface.
pub fn exists(iface: &str) -> bool {
    fs::exists(format!("/sys/class/net/{iface}")).unwrap_or(false)
}

fn signal(dbm: i32) -> String {
    let word = ["Weak", "Fair", "Good", "Very good"][wifi::bars(dbm) - 1];
    format!("{word} ({dbm} dBm)")
}

/// The default route's router (/proc/net/route: hex, in the byte order of the CPU).
fn router(routes: &str, iface: &str) -> Option<Ipv4Addr> {
    routes.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let [name, "00000000", router, ..] = f[..] else { return None };
        let r = Ipv4Addr::from(u32::from_str_radix(router, 16).ok()?.to_ne_bytes());
        (name == iface && !r.is_unspecified()).then_some(r)
    })
}

/// dhcp.rs marks each line with its interface.
fn dns(resolv: &str, iface: &str) -> String {
    let server = |l: &str| Some(l.strip_suffix(iface)?.strip_suffix(" # ")?.strip_prefix("nameserver ")?.to_string());
    resolv.lines().filter_map(server).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_settings() {
        let r = "Iface\tDestination\tGateway\nwt0\t00005064\t00000000\neth0\t00000000\t0101A8C0\t0003\neth0\t0001A8C0\t00000000\n";
        assert_eq!(router(r, "eth0"), Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(router(r, "wlan0"), None);
        let d = "search lan # eth0\nnameserver 1.1.1.1 # eth0\nnameserver 8.8.8.8 # eth0\nnameserver 9.9.9.9 # wlan0\n";
        assert_eq!(dns(d, "eth0"), "1.1.1.1, 8.8.8.8");
        assert_eq!(signal(-58), "Good (-58 dBm)");
    }
}
