//! The window and tray icon. Shipped as "IPA Installer.exe".
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    ipa_installer::window::run();
    #[cfg(not(windows))]
    eprintln!("The window is only for Windows. Use the ipa-installer command instead.");
}
