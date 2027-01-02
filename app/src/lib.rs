//! Installs IPAs on an iPhone with your own Apple ID, and keeps them renewed.
//! `main.rs` is the command line; `window.rs` is the window and tray icon.

pub mod apple;
pub mod copy;
pub mod crashes;
pub mod direct;
pub mod github;
pub mod host;
pub mod inbox;
pub mod install;
pub mod iphones;
pub mod phone;
pub mod plan;
pub mod renew;
pub mod restore;
pub mod store;
pub mod testing;
pub mod view;
#[cfg(windows)]
pub mod window;
pub mod worker;

/// The engine brings in two TLS backends, and rustls refuses to choose between them.
pub fn choose_tls() {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .ok();
}

/// The hour of the day on this PC's clock.
#[cfg(windows)]
pub fn local_hour() -> u32 {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut time = SYSTEMTIME::default();
    // SAFETY: the call only fills in `time`.
    unsafe { GetLocalTime(&mut time) };
    time.wHour.into()
}

#[cfg(not(windows))]
pub fn local_hour() -> u32 {
    (now() / renew::HOUR % 24) as u32
}

/// Seconds since 1970, by this PC's clock.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
