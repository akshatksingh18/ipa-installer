//! Signing in to Apple and getting a signing certificate.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use plume_core::auth::Account;
use plume_core::auth::anisette_data::AnisetteData;
use plume_core::developer::DeveloperSession;
use plume_core::{AnisetteConfiguration, CertificateIdentity, Error};

use crate::host::Host;
use crate::install::Stop;
use crate::store::{SavedAccount, Store, impactor_key};

/// Servers that answer "what would a real Mac say?", which Apple requires at sign-in. The first is
/// the one Impactor uses; the others are only used after asking.
const IDENTITY_SERVERS: &[&str] = &[
    "https://mac-ani.jkcoxson.com",
    "https://ani.sidestore.io",
    "https://ani.jkcoxson.com",
];

const CERTIFICATE_NAME: &str = "IPA Installer";
const TOO_MANY_CERTIFICATES: i64 = 7460;

const NO_ACCOUNT_REQUEST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Header</key><dict><key>Version</key><string>1.0.1</string></dict>
<key>Request</key><dict><key>o</key><string>init</string></dict>
</dict></plist>"#;

pub async fn sign_in(store: &Store, host: &dyn Host) -> Result<(DeveloperSession, SavedAccount)> {
    match saved_sign_in(store, host).await? {
        Some(signed_in) => Ok(signed_in),
        None => new_sign_in(store, host).await,
    }
}

/// Uses the saved sign-in and never asks anything. `None` means a new sign-in is needed.
pub async fn saved_sign_in(
    store: &Store,
    host: &dyn Host,
) -> Result<Option<(DeveloperSession, SavedAccount)>> {
    let saved = store.account().unwrap_or_else(|error| {
        host.say(&format!("The saved sign-in could not be read ({error:#})."));
        None
    });
    if let Some(saved) = saved {
        if !is_up(&saved.identity_server).await {
            return Err(Stop::Network(format!(
                "The Mac identity server ({}) can't be reached",
                saved.identity_server
            ))
            .into());
        }
        let config = identity(store, &saved.identity_server)?;
        match DeveloperSession::new(saved.adsid.clone(), saved.token.clone(), config).await {
            Ok(session) => {
                host.say("Using the saved sign-in.");
                return Ok(Some((session, saved)));
            }
            Err(Error::DeveloperApi { .. }) => {
                host.say("Apple ended the saved sign-in.");
            }
            Err(error) => {
                return Err(Stop::Network(format!("Could not reach Apple: {error}")).into());
            }
        }
    }
    Ok(None)
}

async fn new_sign_in(store: &Store, host: &dyn Host) -> Result<(DeveloperSession, SavedAccount)> {
    let server = pick_server(host).await?;
    host.say("Your password goes only to Apple and is not saved.");
    host.say(&format!(
        "{server} supplies the Mac identity Apple expects. It never gets your password."
    ));
    let credentials = host.credentials()?;
    let email = credentials.0.clone();
    host.say("Getting a Mac identity (can take a minute the first time)...");
    let mac = AnisetteData::new(identity(store, &server)?)
        .await
        .context("Could not get a Mac identity")?;
    host.say("Signing in with Apple...");
    let account = Account::login_with_anisette(
        || Ok(credentials.clone()),
        |request| host.code(&request).map_err(|e| format!("{e:#}")),
        mac,
    )
    .await
    .map_err(explain_sign_in)?;
    drop(credentials);

    let session = DeveloperSession::using_account(account).await?;
    let team_id = pick_team(&session, host).await?;
    let saved = SavedAccount {
        email,
        adsid: session.adsid().clone(),
        token: session.xcode_gs_token().clone(),
        team_id,
        identity_server: server,
    };
    store.save_account(&saved)?;
    host.say("Signed in. The sign-in is saved, encrypted, for next time.");
    Ok((session, saved))
}

fn explain_sign_in(error: Error) -> anyhow::Error {
    match error {
        Error::AuthSrpWithMessage(_, message) => anyhow!("Apple refused the sign-in: {message}"),
        Error::Bad2faCode => anyhow!("That code was not right. Start again to get a new one"),
        Error::ExtraStep(step) => anyhow!(
            "Apple wants an extra step first ({step}). Sign in at account.apple.com, finish it there, then try again"
        ),
        Error::GeneralHttpError { status: 503, .. } => anyhow!(
            "Apple turned the sign-in away (503). This is not about your password. Try once more in a few minutes; if it repeats, Apple has probably started refusing the Mac identity this app uses"
        ),
        other => anyhow!(other).context("Sign-in failed"),
    }
}

async fn pick_team(session: &DeveloperSession, host: &dyn Host) -> Result<String> {
    let teams = session.qh_list_teams().await?.teams;
    match teams.as_slice() {
        [] => bail!("This Apple ID has no developer team. Sign in once at developer.apple.com"),
        [team] => Ok(team.team_id.clone()),
        _ => {
            let labels: Vec<String> = teams
                .iter()
                .map(|t| format!("{} ({})", t.name, t._type))
                .collect();
            let choice = host.choose("Sign with which team?", &labels)?;
            Ok(teams[choice].team_id.clone())
        }
    }
}

fn identity(store: &Store, server: &str) -> Result<AnisetteConfiguration> {
    Ok(AnisetteConfiguration::default()
        .set_anisette_url_v3(server.to_string())
        .set_configuration_path(store.identity_dir(server)?))
}

async fn pick_server(host: &dyn Host) -> Result<String> {
    for (index, server) in IDENTITY_SERVERS.iter().enumerate() {
        if !is_up(server).await {
            host.say(&format!("{server} is not answering."));
            continue;
        }
        let agreed = index == 0
            || host.confirm(
                &format!("The usual Mac identity server is down. Use {server} instead?"),
                false,
            )?;
        if agreed {
            return Ok(server.to_string());
        }
    }
    bail!("No Mac identity server is available, so Apple sign-in cannot work right now")
}

pub async fn is_up(server: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct ClientInfo {
        client_info: String,
        user_agent: String,
    }
    let ask = async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .build()?;
        client
            .get(format!("{server}/v3/client_info"))
            .send()
            .await?
            .error_for_status()?
            .json::<ClientInfo>()
            .await
    };
    ask.await
        .is_ok_and(|info| !info.client_info.is_empty() && !info.user_agent.is_empty())
}

/// Goes as far as Apple allows without an account: reaches the sign-in server and gets a working
/// Mac identity, the same one a later sign-in reuses.
pub async fn check_sign_in(store: &Store, host: &dyn Host) -> Result<()> {
    let server = store
        .account()?
        .map_or(IDENTITY_SERVERS[0].to_string(), |a| a.identity_server);
    if !is_up(&server).await {
        bail!("{server} is not answering");
    }
    host.say(&format!("{server} is working."));
    plume_core::client()?
        .get("https://gsa.apple.com/grandslam/GsService2/lookup")
        .send()
        .await
        .context("Could not make a secure connection to Apple")?;
    host.say("Secure connection to Apple's sign-in server works.");
    let mac = AnisetteData::new(identity(store, &server)?)
        .await
        .context("Could not get a Mac identity")?;
    host.say("Mac identity works.");
    // Sent like a real sign-in but naming no account. Apple answers 503 to a Mac it refuses.
    let reply = plume_core::client()?
        .post("https://gsa.apple.com/grandslam/GsService2")
        .header("X-MMe-Client-Info", mac.get_header("x-mme-client-info")?)
        .header("Content-Type", "text/x-xml-plist")
        .header("Accept", "*/*")
        .header("User-Agent", "akd/1.0 CFNetwork/978.0.7 Darwin/18.7.0")
        .body(NO_ACCOUNT_REQUEST)
        .send()
        .await
        .context("Could not reach Apple's sign-in")?;
    if !reply.status().is_success() {
        bail!(
            "Apple is refusing the Mac identity this app uses ({})",
            reply.status().as_u16()
        );
    }
    host.say("Apple accepts this Mac identity.");
    Ok(())
}

/// The certificate this app already uses, if it still works. Never asks and never makes one.
pub async fn saved_certificate(
    store: &Store,
    session: &DeveloperSession,
    team_id: &String,
) -> Result<Option<CertificateIdentity>> {
    let Some(key) = store.signing_key(team_id)? else {
        return Ok(None);
    };
    Ok(CertificateIdentity::from_saved_key(session, team_id, &key).await?)
}

/// Finds or makes the signing certificate. Nothing here can revoke one: the engine has no code
/// for it, so Impactor's and Sideloadly's certificates are safe.
pub async fn certificate(
    store: &Store,
    host: &dyn Host,
    session: &DeveloperSession,
    team_id: &String,
) -> Result<CertificateIdentity> {
    if let Some(identity) = saved_certificate(store, session, team_id).await? {
        host.say("Using the saved signing certificate.");
        return Ok(identity);
    }

    if let Some(key) = impactor_key(team_id)
        && let Some(identity) = CertificateIdentity::from_saved_key(session, team_id, &key).await?
    {
        host.say("Impactor already has a working certificate on this PC.");
        host.say("Sharing it keeps the apps it signed working and uses no extra certificate.");
        if host.confirm("Share Impactor's certificate?", true)? {
            store.save_signing_key(team_id, &key)?;
            return Ok(identity);
        }
    }

    host.say("Asking Apple for a new signing certificate...");
    // Saved first: if anything fails after Apple issues it, the next run finds it again.
    let key = CertificateIdentity::new_key()?;
    store.save_signing_key(team_id, &key)?;
    match CertificateIdentity::request_new(session, team_id, &CERTIFICATE_NAME.to_string(), &key)
        .await
    {
        Ok(identity) => Ok(identity),
        Err(Error::DeveloperApi {
            result_code: TOO_MANY_CERTIFICATES,
            message,
            ..
        }) => {
            host.say(&format!(
                "Apple will not issue another certificate: {message}"
            ));
            host.say("Certificates on this account now:");
            for cert in session.qh_list_certs(team_id).await?.certificates {
                host.say(&format!(
                    "  - {} (expires {})",
                    cert.machine_name.as_deref().unwrap_or("unnamed"),
                    day(&cert.expiration_date)
                ));
            }
            bail!(
                "Stopped without removing any certificate, because apps signed with it would stop opening"
            )
        }
        Err(error) => Err(anyhow!(error)).context("Could not get a signing certificate"),
    }
}

pub fn day(date: &plist::Date) -> String {
    date.to_xml_format().chars().take(10).collect()
}

/// Seconds since 1970, as `renew.rs` counts time.
pub fn seconds(date: &plist::Date) -> i64 {
    let time = std::time::SystemTime::from(*date);
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key made by one library must load in the one that signs apps.
    #[tokio::test]
    async fn a_new_key_can_sign() {
        let key = CertificateIdentity::new_key().unwrap();
        assert!(key.starts_with("-----BEGIN PRIVATE KEY-----"));

        let file =
            std::env::temp_dir().join(format!("ipa-installer-key-{}.pem", std::process::id()));
        std::fs::write(&file, &key).unwrap();
        let loaded = CertificateIdentity::new_with_paths(Some(vec![file.clone()])).await;
        std::fs::remove_file(&file).unwrap();
        assert!(loaded.unwrap().key.is_some());
    }
}
