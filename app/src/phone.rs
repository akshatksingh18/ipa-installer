//! Finding the iPhone and reading what is installed on it.

use anyhow::{Context, Result, bail};
use idevice::IdeviceService;
use idevice::amfi::AmfiClient;
use idevice::installation_proxy::InstallationProxyClient;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection};
use plume_utils::Device;

use crate::plan::InstalledApp;

const LABEL: &str = "ipa-installer";

/// Connected iPhones, one entry each, preferring the cable over Wi-Fi.
pub async fn connected() -> Result<Vec<Device>> {
    let mut usbmuxd = UsbmuxdConnection::default().await.context(
        "Could not reach Apple's device service. Open the Apple Devices app, then try again",
    )?;
    let mut found = usbmuxd.get_devices().await?;
    found.sort_by_key(|d| !matches!(d.connection_type, Connection::Usb));

    let mut phones: Vec<Device> = Vec::new();
    for device in found {
        if phones.iter().all(|p| p.udid != device.udid) {
            phones.push(Device::new(device).await);
        }
    }
    Ok(phones)
}

pub fn is_on_cable(phone: &Device) -> bool {
    phone
        .usbmuxd_device
        .as_ref()
        .is_some_and(|d| matches!(d.connection_type, Connection::Usb))
}

pub async fn installed_apps(phone: &Device) -> Result<Vec<InstalledApp>> {
    let Some(device) = &phone.usbmuxd_device else {
        bail!("The iPhone is no longer connected");
    };
    let provider = device.to_provider(UsbmuxdAddr::default(), LABEL);
    let mut proxy = InstallationProxyClient::connect(&provider)
        .await
        .context("Could not open the iPhone. Unlock it and tap Trust if it asks")?;
    let apps = proxy.get_apps(Some("User"), None).await?;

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
                sideloaded: signer.starts_with("Apple Development")
                    || signer.starts_with("iPhone Developer"),
                id,
            }
        })
        .collect())
}

/// Whether Developer Mode is on, or `None` when the phone will not say.
pub async fn developer_mode(phone: &Device) -> Option<bool> {
    let provider = phone
        .usbmuxd_device
        .as_ref()?
        .to_provider(UsbmuxdAddr::default(), LABEL);
    let mut amfi = AmfiClient::connect(&provider).await.ok()?;
    amfi.get_developer_mode_status().await.ok()
}
