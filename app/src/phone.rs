//! Finding the iPhone and reading what is installed on it.

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use idevice::afc::AfcClient;
use idevice::afc::opcode::AfcFopenMode;
use idevice::amfi::AmfiClient;
use idevice::crashreportcopymobile::{CrashReportCopyMobileClient, flush_reports};
use idevice::house_arrest::HouseArrestClient;
use idevice::installation_proxy::InstallationProxyClient;
use idevice::misagent::MisagentClient;
use idevice::usbmuxd::{Connection, UsbmuxdConnection, UsbmuxdDevice};
use idevice::{Idevice, IdeviceError, IdeviceService};
use plume_core::MobileProvision;
use plume_utils::Device;
use tokio::io::AsyncReadExt;

use crate::plan::InstalledApp;
use crate::{apple, direct};

const LABEL: &str = "ipa-installer";
const ANSWER: Duration = Duration::from_secs(15);
const LIST: Duration = Duration::from_secs(30);

/// Connected iPhones, one entry each, preferring the cable over Wi-Fi. When Apple's device service
/// has none that answers, looks for a trusted one on the Wi-Fi itself.
pub async fn connected() -> Result<Vec<Device>> {
    let listed = listed().await;
    let mut answering: Vec<Device> = Vec::new();
    let mut silent: Vec<Device> = Vec::new();
    for device in listed.as_deref().unwrap_or_default() {
        if answering.iter().any(|p| p.udid == device.udid) {
            continue;
        }
        let phone = tokio::time::timeout(ANSWER, Device::new(device.clone())).await;
        match phone {
            Ok(phone) if !phone.name.is_empty() => answering.push(phone),
            Ok(phone) => silent.push(phone),
            Err(_) => {}
        }
    }
    if answering.is_empty() {
        answering = on_wifi().await;
    }
    if !answering.is_empty() {
        return Ok(answering);
    }
    listed?;
    // Kept so the next step can say why, such as a missing tap on Trust.
    silent.dedup_by(|a, b| a.udid == b.udid);
    Ok(silent)
}

/// Trusted iPhones reached without Apple's device service.
pub async fn on_wifi() -> Vec<Device> {
    let mut phones = Vec::new();
    for (trusted, address) in direct::search().await {
        if let Ok(phone) = direct::connect(trusted, address).await {
            phones.push(phone);
        }
    }
    phones
}

/// What Apple's device service lists, cable first.
async fn listed() -> Result<Vec<UsbmuxdDevice>> {
    let ask = async {
        let mut usbmuxd = UsbmuxdConnection::default().await?;
        usbmuxd.get_devices().await
    };
    let mut found = tokio::time::timeout(ANSWER, ask)
        .await
        .context("Apple's device service did not answer. Restart the Apple Devices app")?
        .context(
            "Could not reach Apple's device service. Open the Apple Devices app, then try again",
        )?;
    found.sort_by_key(|d| !matches!(d.connection_type, Connection::Usb));
    Ok(found)
}

pub fn is_on_cable(phone: &Device) -> bool {
    phone
        .usbmuxd_device
        .as_ref()
        .is_some_and(|d| matches!(d.connection_type, Connection::Usb))
}

pub async fn installed_apps(phone: &Device) -> Result<Vec<InstalledApp>> {
    let provider = phone.provider(LABEL)?;
    let ask = async {
        let mut proxy = InstallationProxyClient::connect(&*provider)
            .await
            .context("Could not open the iPhone. Unlock it and tap Trust if it asks")?;
        anyhow::Ok(proxy.get_apps(Some("User"), None).await?)
    };
    // An iPhone that falls asleep says nothing, so do not wait for it forever.
    let apps = tokio::time::timeout(LIST, ask)
        .await
        .context("The iPhone went quiet")??;

    Ok(apps
        .into_iter()
        .map(|(id, info)| {
            let text = |key: &str| {
                info.as_dictionary()
                    .and_then(|d| d.get(key))
                    .and_then(|v| v.as_string())
                    .unwrap_or_default()
                    .to_string()
            };
            let signer = text("SignerIdentity");
            let mut name = text("CFBundleDisplayName");
            if name.is_empty() {
                name = text("CFBundleName");
            }
            InstalledApp {
                name,
                version: text("CFBundleShortVersionString"),
                build: text("CFBundleVersion"),
                program: text("CFBundleExecutable"),
                sideloaded: signer.starts_with("Apple Development")
                    || signer.starts_with("iPhone Developer"),
                id,
            }
        })
        .collect())
}

/// Whether Developer Mode is on, or `None` when the phone will not say.
pub async fn developer_mode(phone: &Device) -> Option<bool> {
    let provider = phone.provider(LABEL).ok()?;
    let ask = async {
        let mut amfi = AmfiClient::connect(&*provider).await.ok()?;
        amfi.get_developer_mode_status().await.ok()
    };
    tokio::time::timeout(ANSWER, ask).await.ok().flatten()
}

/// How an iPhone is connected, without opening it: "cable", "wifi" or "none".
pub async fn presence() -> &'static str {
    let listed = listed().await.unwrap_or_default();
    if listed
        .iter()
        .any(|d| matches!(d.connection_type, Connection::Usb))
    {
        "cable"
    } else if !listed.is_empty() || !direct::search().await.is_empty() {
        "wifi"
    } else {
        "none"
    }
}

/// When each sideloaded app stops opening, by app ID, read from the permission files on the iPhone.
pub async fn expiries(phone: &Device) -> Result<HashMap<String, i64>> {
    let provider = phone.provider(LABEL)?;
    let read = async { MisagentClient::connect(&*provider).await?.copy_all().await };
    let profiles = tokio::time::timeout(LIST, read)
        .await
        .context("The iPhone went quiet")??;

    let mut expiries = HashMap::new();
    for profile in profiles {
        let Ok(profile) = MobileProvision::load_with_bytes(profile) else {
            continue;
        };
        let Some(id) = profile.bundle_id() else {
            continue;
        };
        let expires = apple::seconds(profile.expiration_date());
        let latest = expiries.entry(id).or_insert(expires);
        *latest = expires.max(*latest);
    }
    Ok(expiries)
}

/// Opens an app's own files.
pub async fn app_files(phone: &Device, id: &str) -> Result<AfcClient> {
    let provider = phone.provider(LABEL)?;
    let open = async {
        let client = HouseArrestClient::connect(&*provider).await?;
        client.vend_container(id).await
    };
    tokio::time::timeout(LIST, open)
        .await
        .context("The iPhone went quiet")?
        .context("The iPhone did not open the app's data")
}

/// The service that lists what runs on the iPhone. The library's own drops the names.
struct Running(Idevice);

impl IdeviceService for Running {
    fn service_name() -> Cow<'static, str> {
        "com.apple.os_trace_relay".into()
    }

    async fn from_stream(idevice: Idevice) -> Result<Self, IdeviceError> {
        Ok(Self(idevice))
    }
}

impl Running {
    /// Asks in text or in binary form, because not every iOS takes both.
    async fn names(&mut self, binary: bool) -> Result<Vec<String>> {
        let mut ask = plist::Dictionary::new();
        ask.insert("Request".into(), "PidList".into());
        let ask = plist::Value::Dictionary(ask);
        let mut message = Vec::new();
        if binary {
            ask.to_writer_binary(&mut message)?;
        } else {
            ask.to_writer_xml(&mut message)?;
        }
        let length = (message.len() as u32).to_be_bytes();
        self.0.send_raw(&[&length[..], &message].concat()).await?;
        self.0.read_raw(1).await?;
        let length = self.0.read_raw(4).await?;
        let length = length.iter().fold(0, |sum, b| sum << 8 | usize::from(*b));
        if length > 4 * 1024 * 1024 {
            bail!("The answer is too long");
        }
        names(&self.0.read_raw(length).await?)
    }
}

/// The program names in the iPhone's answer.
fn names(answer: &[u8]) -> Result<Vec<String>> {
    let answer: plist::Dictionary = plist::from_bytes(answer)?;
    let running = answer
        .get("Payload")
        .and_then(|v| v.as_dictionary())
        .filter(|running| !running.is_empty())
        .context("The answer lists nothing")?;
    Ok(running
        .values()
        .filter_map(|v| v.as_dictionary()?.get("ProcessName")?.as_string())
        .map(String::from)
        .collect())
}

/// Long names arrive cut off.
fn is_program(name: &str, program: &str) -> bool {
    name == program || (name.len() >= 15 && program.starts_with(name))
}

/// The names of all programs that run on the iPhone.
pub async fn running(phone: &Device) -> Result<Vec<String>> {
    let provider = phone.provider(LABEL)?;
    let ask = async |binary| {
        let ask = async { Running::connect(&*provider).await?.names(binary).await };
        tokio::time::timeout(ANSWER, ask)
            .await
            .context("The iPhone went quiet")?
    };
    let names = match ask(false).await {
        Ok(names) => names,
        Err(first) => ask(true)
            .await
            .with_context(|| format!("Not in text form ({first:#}) and not in binary form"))?,
    };
    if names.is_empty() {
        bail!("The answer names nothing");
    }
    Ok(names)
}

/// Whether an app is open, also in the background.
pub async fn is_open(phone: &Device, app: &InstalledApp) -> Result<bool> {
    if app.program.is_empty() {
        bail!("The iPhone did not name the app's program");
    }
    let names = running(phone).await?;
    Ok(names.iter().any(|name| is_program(name, &app.program)))
}

/// Opens the iPhone's crash reports.
pub async fn crash_files(phone: &Device) -> Result<AfcClient> {
    let provider = phone.provider(LABEL)?;
    // Asks it to add the latest ones. Without that, they come next time.
    tokio::time::timeout(ANSWER, flush_reports(&*provider))
        .await
        .ok();
    let client = tokio::time::timeout(LIST, CrashReportCopyMobileClient::connect(&*provider))
        .await
        .context("The iPhone went quiet")?
        .context("The iPhone did not open its crash reports")?;
    Ok(client.to_afc_client())
}

/// One step of reading files. An iPhone that fell asleep gives no error, only silence.
/// `None` when the iPhone refuses this one file or folder.
pub async fn step<T>(work: impl Future<Output = Result<T, IdeviceError>>) -> Result<Option<T>> {
    match tokio::time::timeout(LIST, work).await {
        Ok(Ok(value)) => Ok(Some(value)),
        Ok(Err(IdeviceError::Afc(_))) => Ok(None),
        Ok(Err(error)) => Err(error).context("The iPhone went quiet"),
        Err(_) => bail!("The iPhone went quiet"),
    }
}

/// Reads a file. `None` when it cannot be opened or holds more than `limit`.
pub async fn read_file(afc: &mut AfcClient, path: &str, limit: usize) -> Result<Option<Vec<u8>>> {
    let Some(mut file) = step(afc.open(path, AfcFopenMode::RdOnly)).await? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    let mut part = vec![0; 1024 * 1024];
    loop {
        let count = tokio::time::timeout(LIST, file.read(&mut part))
            .await
            .context("The iPhone went quiet")?
            .context("The iPhone stopped sending a file")?;
        bytes.extend_from_slice(&part[..count]);
        if count == 0 || bytes.len() > limit {
            break;
        }
    }
    tokio::time::timeout(ANSWER, file.close()).await.ok();
    Ok((bytes.len() <= limit).then_some(bytes))
}

/// Writes a new file. False when the iPhone refuses.
pub async fn write_file(afc: &mut AfcClient, path: &str, bytes: &[u8]) -> Result<bool> {
    let Some(mut file) = step(afc.open(path, AfcFopenMode::WrOnly)).await? else {
        return Ok(false);
    };
    let mut done = true;
    for part in bytes.chunks(1024 * 1024) {
        done = step(file.write_entire(part)).await?.is_some();
        if !done {
            break;
        }
    }
    Ok(step(file.close()).await?.is_some() && done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_apps_are_recognized() {
        let answer = br#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>Payload</key><dict><key>12</key><dict><key>ProcessName</key><string>MyApp</string>
            </dict></dict></dict></plist>"#;
        assert_eq!(names(answer).unwrap(), ["MyApp"]);
        assert!(names(br#"<plist version="1.0"><dict/></plist>"#).is_err());
        assert!(is_program("MyApp", "MyApp"));
        assert!(!is_program("MyApp", "MyAppTwo"));
        assert!(is_program("AVeryLongProgra", "AVeryLongProgram"));
    }
}
