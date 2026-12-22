//! Installs IPAs on an iPhone with your own Apple ID, and keeps them renewed.
//! `main.rs` is the command line; `window.rs` is the window and tray icon.

pub mod apple;
pub mod direct;
pub mod host;
pub mod inbox;
pub mod install;
pub mod phone;
pub mod plan;
pub mod renew;
pub mod store;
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

/// Seconds since 1970, by this PC's clock.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
