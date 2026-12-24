//! Finding a trusted iPhone on the Wi-Fi without Apple's device service, which waits for the iPhone
//! to announce itself and so loses it for long stretches. This asks instead.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use idevice::IdeviceService;
use idevice::lockdown::LockdownClient;
use idevice::pairing_file::PairingFile;
use plume_utils::{Device, Direct};
use socket2::SockRef;

use crate::iphones::same;

const SERVICE: &str = "_apple-mobdev2._tcp.local";
const MULTICAST: (Ipv4Addr, u16) = (Ipv4Addr::new(224, 0, 0, 251), 5353);
const SEARCH: Duration = Duration::from_secs(4);
const ANSWER: Duration = Duration::from_secs(15);

/// An iPhone that was told to trust this PC, from the record Apple's software keeps.
#[derive(Clone)]
pub struct Trusted {
    udid: String,
    pairing: PairingFile,
}

impl Trusted {
    pub fn udid(&self) -> &str {
        &self.udid
    }
}

/// The trusted iPhones besides this one.
pub fn others(udid: &str) -> Vec<String> {
    let trusted = trusted().into_iter().map(|t| t.udid);
    trusted.filter(|other| !same(other, udid)).collect()
}

/// Every iPhone that trusts this PC.
fn trusted() -> Vec<Trusted> {
    let folder = std::env::var_os("ProgramData")
        .map(|data| PathBuf::from(data).join("Apple").join("Lockdown"));
    folder
        .and_then(|folder| std::fs::read_dir(folder).ok())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            // `SystemConfiguration.plist` sits beside them and does not read as a record.
            let pairing = PairingFile::read_from_file(&path).ok()?;
            let udid = path.file_stem()?.to_str()?.to_string();
            Some(Trusted { udid, pairing })
        })
        .collect()
}

/// Trusted iPhones that answer on this Wi-Fi, with their addresses, besides those in `known`.
pub async fn search(known: &[String]) -> Vec<(Trusted, IpAddr)> {
    let known = known.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut trusted = trusted();
        trusted.retain(|t| known.iter().all(|udid| !same(udid, &t.udid)));
        let ids: Vec<&str> = trusted
            .iter()
            .map(|t| t.pairing.wifi_mac_address.as_str())
            .collect();
        ask(&ids)
            .into_iter()
            .map(|(index, address)| (trusted[index].clone(), address))
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Connects to an iPhone that `search` found, making sure it is the one that trusts this PC.
pub async fn connect(phone: Trusted, address: IpAddr) -> Result<Device> {
    let mut direct = Direct::new(address, phone.pairing);
    let open = async {
        let mut lockdown = LockdownClient::connect(&direct.provider("ipa-installer")).await?;
        lockdown.start_session(direct.pairing()).await?;
        lockdown.get_value(None, None).await
    };
    let values = tokio::time::timeout(ANSWER, open)
        .await
        .context("The iPhone did not answer over Wi-Fi")??;
    let text = |key: &str| {
        values
            .as_dictionary()
            .and_then(|d| d.get(key))
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    };
    if text("UniqueDeviceID") != phone.udid {
        bail!("Another iPhone answered");
    }
    tokio::time::timeout(ANSWER, direct.keep_alive())
        .await
        .context("The iPhone did not answer over Wi-Fi")??;
    Ok(Device {
        name: text("DeviceName").to_string(),
        udid: phone.udid,
        device_id: 0,
        usbmuxd_device: None,
        direct: Some(direct),
        is_mac: false,
    })
}

/// Asks every network this PC is on, until each ID has answered or time is up.
fn ask(ids: &[&str]) -> Vec<(usize, IpAddr)> {
    let mut found: Vec<(usize, IpAddr)> = Vec::new();
    let sockets: Vec<UdpSocket> = networks().into_iter().filter_map(open_socket).collect();
    if ids.is_empty() || sockets.is_empty() {
        return found;
    }
    let question = question();
    let start = Instant::now();
    let mut asked = None;
    let mut reply = [0u8; 9000];
    while found.len() < ids.len() && start.elapsed() < SEARCH {
        // Wi-Fi drops these easily and a sleeping iPhone misses some, so ask every second.
        if asked.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(1)) {
            asked = Some(Instant::now());
            for socket in &sockets {
                socket.send_to(&question, MULTICAST).ok();
            }
        }
        for socket in &sockets {
            let Ok((size, from)) = socket.recv_from(&mut reply) else {
                continue;
            };
            for (index, id) in ids.iter().enumerate() {
                if found.iter().all(|(i, _)| *i != index) && names(&reply[..size], id) {
                    found.push((index, from.ip()));
                }
            }
        }
    }
    found
}

/// This PC's own addresses, one per network.
fn networks() -> Vec<Ipv4Addr> {
    let Ok(name) = std::env::var("COMPUTERNAME") else {
        return Vec::new();
    };
    (name.as_str(), 0)
        .to_socket_addrs()
        .into_iter()
        .flatten()
        .filter_map(|address| match address {
            SocketAddr::V4(v4) if !v4.ip().is_loopback() && !v4.ip().is_link_local() => {
                Some(*v4.ip())
            }
            _ => None,
        })
        .collect()
}

fn open_socket(network: Ipv4Addr) -> Option<UdpSocket> {
    let socket = UdpSocket::bind((network, 0)).ok()?;
    SockRef::from(&socket).set_multicast_if_v4(&network).ok()?;
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .ok()?;
    Some(socket)
}

/// "Who offers iPhone sync here? Answer me directly."
fn question() -> Vec<u8> {
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for part in SERVICE.split('.') {
        packet.push(part.len() as u8);
        packet.extend(part.as_bytes());
    }
    packet.extend([0, 0, 12, 0x80, 1]);
    packet
}

/// Whether a reply is from the iPhone with this Wi-Fi ID. It names itself `<id>@<address>`.
fn names(reply: &[u8], id: &str) -> bool {
    let has = |text: &[u8]| {
        reply
            .windows(text.len())
            .any(|part| part.eq_ignore_ascii_case(text))
    };
    !id.is_empty() && has(b"_apple-mobdev2") && has(format!("{id}@").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_for_iphone_sync() {
        let packet = question();
        assert_eq!(packet[5], 1);
        assert_eq!(&packet[12..28], b"\x0e_apple-mobdev2\x04");
        assert!(packet.ends_with(b"\x05local\x00\x00\x0c\x80\x01"));
    }

    #[test]
    fn only_the_trusted_iphone_counts() {
        let reply = b"\x00\x0e_apple-mobdev2\x04_tcp\x05local\x00\x20AA:bb:cc:00:11:22@fe80::1";
        assert!(names(reply, "aa:bb:cc:00:11:22"));
        assert!(!names(reply, "aa:bb:cc:00:11:23"));
        assert!(!names(reply, ""));
        assert!(!names(b"aa:bb:cc:00:11:22@fe80::1", "aa:bb:cc:00:11:22"));
    }
}
