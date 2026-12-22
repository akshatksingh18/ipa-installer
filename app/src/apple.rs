//! Signing in to Apple and getting a signing certificate.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use dialoguer::{Confirm, Input, Password, Select};
use plume_core::auth::anisette_data::AnisetteData;
use plume_core::auth::{Account, TwoFactorAction, TwoFactorMethod, TwoFactorRequest};
use plume_core::developer::DeveloperSession;
use plume_core::{AnisetteConfiguration, CertificateIdentity, Error};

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

pub async fn sign_in(store: &Store) -> Result<(DeveloperSession, SavedAccount)> {
    match saved_sign_in(store).await? {
        Some(signed_in) => Ok(signed_in),
        None => new_sign_in(store).await,
    }
}

/// Uses the saved sign-in and never asks anything. `None` means a new sign-in is needed.
pub async fn saved_sign_in(store: &Store) -> Result<Option<(DeveloperSession, SavedAccount)>> {
    let saved = store.account().unwrap_or_else(|error| {
        println!("  The saved sign-in could not be read ({error:#}), so sign in again.");
        None
    });
    if let Some(saved) = saved {
        if !is_up(&saved.identity_server).await {
            bail!(
                "The Mac identity server ({}) is not answering. Try again later, or run \"sign-out\" to pick another one",
                saved.identity_server
            );
        }
        let config = identity(store, &saved.identity_server)?;
        match DeveloperSession::new(saved.adsid.clone(), saved.token.clone(), config).await {
            Ok(session) => {
                println!("  Signed in as {}.", saved.email);
                return Ok(Some((session, saved)));
            }
            Err(Error::DeveloperApi { .. }) => {
                println!("  Apple ended the saved sign-in, so sign in again.");
            }
            Err(error) => return Err(anyhow!(error).context("Could not reach Apple")),
        }
    }
    Ok(None)
}

async fn new_sign_in(store: &Store) -> Result<(DeveloperSession, SavedAccount)> {
    let server = pick_server().await?;
    println!("  Your password goes only to Apple and is not saved.");
    println!("  {server} supplies the Mac identity Apple expects. It never gets your password.");

    let email: String = Input::new()
        .with_prompt("  Apple ID email")
        .interact_text()?;
    let email = email.trim().to_string();
    let password = Password::new()
        .with_prompt("  Password (hidden while you type)")
        .interact()?;

    let credentials = (email.clone(), password);
    println!("  Getting a Mac identity (can take a minute the first time)...");
    let mac = AnisetteData::new(identity(store, &server)?)
        .await
        .context("Could not get a Mac identity")?;
    println!("  Signing in with Apple...");
    let account = Account::login_with_anisette(|| Ok(credentials.clone()), ask_for_code, mac)
        .await
        .map_err(explain_sign_in)?;
    drop(credentials);

    let session = DeveloperSession::using_account(account).await?;
    let team_id = pick_team(&session).await?;
    let saved = SavedAccount {
        email,
        adsid: session.adsid().clone(),
        token: session.xcode_gs_token().clone(),
        team_id,
        identity_server: server,
    };
    store.save_account(&saved)?;
    println!("  Signed in. The sign-in is saved, encrypted, for next time.");
    Ok((session, saved))
}

fn ask_for_code(request: TwoFactorRequest) -> Result<TwoFactorAction, String> {
    let phones = &request.trusted_phone_numbers;
    let prompt = match request.method {
        TwoFactorMethod::Sms => "  Code from the text message",
        TwoFactorMethod::Device if phones.is_empty() => "  Code shown on your Apple device",
        TwoFactorMethod::Device => {
            "  Code shown on your Apple device (or type sms for a text message)"
        }
    };
    let answer: String = Input::new()
        .with_prompt(prompt)
        .interact_text()
        .map_err(|e| e.to_string())?;
    let answer = answer.trim();

    if !answer.eq_ignore_ascii_case("sms") || phones.is_empty() {
        return Ok(TwoFactorAction::SubmitCode(answer.to_string()));
    }
    let labels: Vec<String> = phones
        .iter()
        .map(|p| format!("Number ending in {}", p.last_two_digits))
        .collect();
    let choice = Select::new()
        .with_prompt("  Send it to")
        .items(&labels)
        .default(0)
        .interact()
        .map_err(|e| e.to_string())?;
    Ok(TwoFactorAction::SendSms(phones[choice].id))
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

async fn pick_team(session: &DeveloperSession) -> Result<String> {
    let teams = session.qh_list_teams().await?.teams;
    match teams.as_slice() {
        [] => bail!("This Apple ID has no developer team. Sign in once at developer.apple.com"),
        [team] => Ok(team.team_id.clone()),
        _ => {
            let labels: Vec<String> = teams
                .iter()
                .map(|t| format!("{} ({})", t.name, t._type))
                .collect();
            let choice = Select::new()
                .with_prompt("  Sign with which team?")
                .items(&labels)
                .default(0)
                .interact()?;
            Ok(teams[choice].team_id.clone())
        }
    }
}

fn identity(store: &Store, server: &str) -> Result<AnisetteConfiguration> {
    Ok(AnisetteConfiguration::default()
        .set_anisette_url_v3(server.to_string())
        .set_configuration_path(store.identity_dir(server)?))
}

async fn pick_server() -> Result<String> {
    for (index, server) in IDENTITY_SERVERS.iter().enumerate() {
        if !is_up(server).await {
            println!("  {server} is not answering.");
            continue;
        }
        let agreed = index == 0
            || Confirm::new()
                .with_prompt(format!("  Use {server} instead?"))
                .default(false)
                .interact()?;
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
pub async fn check_sign_in(store: &Store) -> Result<()> {
    let server = store
        .account()?
        .map_or(IDENTITY_SERVERS[0].to_string(), |a| a.identity_server);
    if !is_up(&server).await {
        bail!("{server} is not answering");
    }
    println!("  {server} is working.");
    plume_core::client()?
        .get("https://gsa.apple.com/grandslam/GsService2/lookup")
        .send()
        .await
        .context("Could not make a secure connection to Apple")?;
    println!("  Secure connection to Apple's sign-in server works.");
    let mac = AnisetteData::new(identity(store, &server)?)
        .await
        .context("Could not get a Mac identity")?;
    println!("  Mac identity works.");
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
    println!("  Apple accepts this Mac identity.");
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
    session: &DeveloperSession,
    team_id: &String,
) -> Result<CertificateIdentity> {
    if let Some(identity) = saved_certificate(store, session, team_id).await? {
        println!("  Using the saved signing certificate.");
        return Ok(identity);
    }

    if let Some(key) = impactor_key(team_id)
        && let Some(identity) = CertificateIdentity::from_saved_key(session, team_id, &key).await?
    {
        println!("  Impactor already has a working certificate on this PC.");
        println!("  Sharing it keeps the apps it signed working and uses no extra certificate.");
        if Confirm::new()
            .with_prompt("  Share Impactor's certificate?")
            .default(true)
            .interact()?
        {
            store.save_signing_key(team_id, &key)?;
            return Ok(identity);
        }
    }

    println!("  Asking Apple for a new signing certificate...");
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
            println!("  Apple will not issue another certificate: {message}");
            println!("  Certificates on this account now:");
            for cert in session.qh_list_certs(team_id).await?.certificates {
                println!(
                    "    - {} (expires {})",
                    cert.machine_name.as_deref().unwrap_or("unnamed"),
                    day(&cert.expiration_date)
                );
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
