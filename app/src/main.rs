//! Installs an IPA on an iPhone with your own Apple ID.

mod apple;
mod phone;
mod plan;
mod store;

use std::io::{IsTerminal, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use dialoguer::{Confirm, Input, Select};
use plume_core::MachO;
use plume_utils::{Bundle, Device, Package, PlistInfoTrait, Signer, SignerMode, SignerOptions};

use plan::{InstalledApp, Outcome};
use store::Store;

const HELP: &str = "\
IPA Installer: installs an IPA on your iPhone with your own Apple ID.

  ipa-installer [file.ipa]        install (asks for the file when none is given)
  ipa-installer update <ipa>      update an installed app without asking anything
  ipa-installer sign-in           sign in once and set up signing; nothing is installed
  ipa-installer check             test the iPhone connection and the way to Apple, no sign-in
  ipa-installer test-sign <ipa>   unpack and sign a throwaway copy; no Apple ID, no iPhone
  ipa-installer sign-out          forget the saved Apple sign-in on this PC";

fn main() {
    // Shown instead of a Rust backtrace; engine code can panic on an unexpected Apple reply.
    std::panic::set_hook(Box::new(|info| {
        eprintln!("\nUnexpected problem: {info}");
    }));

    // The engine brings in two TLS backends, and rustls refuses to choose between them.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .ok();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let runtime = tokio::runtime::Runtime::new().expect("could not start");
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| runtime.block_on(run(&args))))
        .unwrap_or_else(|_| Err(anyhow!("Stopped because of the problem above")));

    let failed = result.is_err();
    if let Err(error) = result {
        eprintln!("\nNot finished: {error:#}");
    }
    // Started by double-click or drag and drop: keep the window open to be read.
    let by_hand = args.first().is_none_or(|a| is_ipa(Path::new(a)));
    if by_hand && std::io::stdin().is_terminal() {
        print!("\nPress Enter to close.");
        std::io::stdout().flush().ok();
        std::io::stdin().read_line(&mut String::new()).ok();
    }
    std::process::exit(i32::from(failed));
}

async fn run(args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => install(None, false).await,
        ["update", ipa] => install(Some(PathBuf::from(ipa)), true).await,
        ["sign-in"] => sign_in().await,
        ["check"] => check().await,
        ["test-sign", ipa] => test_sign(Path::new(ipa)).await,
        ["sign-out"] => {
            let had_one = Store::open()?.forget_account()?;
            println!(
                "{}",
                if had_one {
                    "Signed out on this PC. The signing key is kept, so installed apps can still be updated."
                } else {
                    "No sign-in was saved."
                }
            );
            Ok(())
        }
        [ipa] if is_ipa(Path::new(ipa)) => install(Some(PathBuf::from(ipa)), false).await,
        _ => {
            println!("{HELP}");
            Ok(())
        }
    }
}

async fn sign_in() -> Result<()> {
    let store = Store::open()?;
    println!("Apple ID");
    let (session, account) = apple::sign_in(&store).await?;
    println!("Signing certificate");
    apple::certificate(&store, &session, &account.team_id).await?;
    println!("Ready. Updates can now run without asking for anything.");
    Ok(())
}

/// With `unattended`, nothing is asked: anything a person should decide stops it instead.
async fn install(ipa: Option<PathBuf>, unattended: bool) -> Result<()> {
    let store = Store::open()?;

    println!("1. iPhone");
    let phone = pick_phone(unattended).await?;
    let apps = phone::installed_apps(&phone).await?;
    describe_phone(&phone, &apps).await;

    println!("\n2. App");
    let ipa = match ipa {
        Some(ipa) => ipa,
        None => pick_ipa()?,
    };
    let package = Staged::open(&ipa)?;
    println!("  {}", package.label());

    println!("\n3. Apple ID");
    let (session, account) = if unattended {
        apple::saved_sign_in(&store)
            .await?
            .context("There is no working saved sign-in. Run \"ipa-installer sign-in\" first")?
    } else {
        apple::sign_in(&store).await?
    };

    println!("\n4. Plan");
    let id = plan::signed_id(&package.source_id, &account.team_id);
    if !confirm_plan(&package, &id, &apps, unattended)? {
        println!("  Nothing was changed.");
        return Ok(());
    }

    println!("\n5. Sign");
    let certificate = if unattended {
        apple::saved_certificate(&store, &session, &account.team_id)
            .await?
            .context(
                "There is no working signing certificate. Run \"ipa-installer sign-in\" first",
            )?
    } else {
        apple::certificate(&store, &session, &account.team_id).await?
    };
    let bundle = package.unpack()?;
    let wanted = entitlements(&bundle)?;
    let mut signer = Signer::new(
        Some(certificate),
        SignerOptions {
            mode: SignerMode::Pem,
            ..Default::default()
        },
    );
    let team = account.team_id.clone();
    signer.modify_bundle(&bundle, &Some(team.clone())).await?;
    session
        .qh_ensure_device(&team, &phone.name, &phone.udid)
        .await
        .context("Could not register the iPhone with Apple")?;
    signer
        .register_bundle(&bundle, &session, &team, false)
        .await
        .context("Could not register the app with Apple")?;

    let profile = signer
        .provisioning_files
        .iter()
        .find(|p| p.bundle_id().as_deref() == Some(id.as_str()))
        .context("Apple's permission file does not match this app")?;
    let expires = apple::day(profile.expiration_date());
    let capabilities = plan::capabilities(wanted.as_ref(), profile.entitlements());
    for capability in &capabilities {
        println!(
            "  {}: {}",
            capability.name,
            if capability.granted {
                "allowed"
            } else {
                "NOT allowed by Apple"
            }
        );
    }
    let missing = capabilities.iter().any(|c| !c.granted);
    if missing && unattended {
        bail!("Stopped before installing: parts of the app would stop working");
    }
    if missing
        && !Confirm::new()
            .with_prompt("  Parts of the app will not work. Install anyway?")
            .default(false)
            .interact()?
    {
        println!("  Nothing was installed.");
        return Ok(());
    }
    signer.sign_bundle(&bundle).await?;
    println!("  Signed.");

    println!("\n6. Install (keep the iPhone unlocked)");
    phone
        .install_app(bundle.bundle_dir(), |percent| async move {
            print!("\r  {percent}%  ");
            std::io::stdout().flush().ok();
        })
        .await
        .map_err(explain_install)?;
    println!();

    let now = phone::installed_apps(&phone).await?;
    let app = now
        .iter()
        .find(|a| a.id == id)
        .context("The iPhone accepted the app but does not list it")?;
    println!(
        "\nDone: {} {} (build {}) is on {}. It stops opening after {expires} unless it is renewed.",
        app.name, app.version, app.build, phone.name
    );
    if phone::developer_mode(&phone).await == Some(false) {
        println!("Turn on Settings > Privacy & Security > Developer Mode before opening it.");
    }
    println!(
        "If iOS says the developer is not trusted: Settings > General > VPN & Device Management."
    );
    Ok(())
}

async fn check() -> Result<()> {
    println!("iPhone");
    let phones = phone::connected().await?;
    if phones.is_empty() {
        println!("  Apple's device service works, but no iPhone is connected.");
    }
    for phone in &phones {
        match phone::installed_apps(phone).await {
            Ok(apps) => describe_phone(phone, &apps).await,
            Err(error) => println!("  {}: {error:#}", phone.name),
        }
    }
    println!("Apple sign-in (no account used)");
    apple::check_sign_in(&Store::open()?).await
}

/// Runs the unpack, rename and sign steps on a temporary copy, without an identity.
async fn test_sign(ipa: &Path) -> Result<()> {
    let package = Staged::open(ipa)?;
    println!("{}", package.label());
    let bundle = package.unpack()?;
    let id = plan::signed_id(&package.source_id, "TESTTEAM00");
    let mut signer = Signer::new(
        None,
        SignerOptions {
            mode: SignerMode::Adhoc,
            custom_identifier: Some(id.clone()),
            ..Default::default()
        },
    );
    signer.modify_bundle(&bundle, &None).await?;
    let wanted = entitlements(&bundle)?.unwrap_or_default();
    signer.sign_bundle(&bundle).await?;

    if bundle.get_bundle_identifier().as_deref() != Some(id.as_str()) {
        bail!("The app ID was not changed");
    }
    if !bundle
        .bundle_dir()
        .join("_CodeSignature/CodeResources")
        .exists()
    {
        bail!("The signature is missing");
    }
    println!("Asks for: {}", list(wanted.keys().map(String::as_str)));
    println!("Test signing works. The copy was deleted.");
    Ok(())
}

async fn pick_phone(unattended: bool) -> Result<Device> {
    let mut phones = phone::connected().await?;
    match phones.len() {
        0 => bail!("No iPhone found. Connect it with a cable, unlock it and tap Trust"),
        1 => Ok(phones.remove(0)),
        _ if unattended => bail!("More than one iPhone is connected"),
        _ => {
            let choice = Select::new()
                .with_prompt("  Which iPhone?")
                .items(&phones)
                .default(0)
                .interact()?;
            Ok(phones.remove(choice))
        }
    }
}

async fn describe_phone(phone: &Device, apps: &[InstalledApp]) {
    println!(
        "  {} is connected by {}.",
        phone.name,
        if phone::is_on_cable(phone) {
            "cable"
        } else {
            "Wi-Fi"
        }
    );
    let mut sideloaded: Vec<_> = apps.iter().filter(|a| a.sideloaded).collect();
    sideloaded.sort_by_key(|a| a.name.to_lowercase());
    println!("  Sideloaded apps: {}", sideloaded.len());
    for app in sideloaded {
        println!("    - {} {} (build {})", app.name, app.version, app.build);
    }
    match phone::developer_mode(phone).await {
        Some(true) => println!("  Developer Mode is on."),
        Some(false) => println!("  Developer Mode is off."),
        None => {}
    }
}

/// Offers the IPAs staged in Downloads\IPAs, newest first, or a typed path.
fn pick_ipa() -> Result<PathBuf> {
    let mut files: Vec<PathBuf> = std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join("Downloads").join("IPAs"))
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| is_ipa(path))
        .collect();
    files.sort_by_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));

    let mut labels: Vec<String> = files
        .iter()
        .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
        .collect();
    labels.push("Another file...".into());
    let choice = Select::new()
        .with_prompt("  Install which app?")
        .items(&labels)
        .default(0)
        .interact()?;
    if choice < files.len() {
        return Ok(files.remove(choice));
    }
    let typed: String = Input::new()
        .with_prompt("  Path of the IPA")
        .interact_text()?;
    Ok(PathBuf::from(typed.trim().trim_matches('"')))
}

fn confirm_plan(
    package: &Staged,
    id: &str,
    apps: &[InstalledApp],
    unattended: bool,
) -> Result<bool> {
    let outcome = plan::outcome(&package.source_id, id, apps);
    let stop = plan::unattended_stop(&outcome, &package.build);
    let safe = match outcome {
        Outcome::Update(now) => {
            println!(
                "  Update {} {} (build {}) to {} (build {}). iOS keeps its data on an update.",
                now.name, now.version, now.build, package.version, package.build
            );
            true
        }
        Outcome::New => {
            println!("  Install {} as a new app.", package.name);
            let full = plan::free_slots_full(apps);
            if full {
                println!(
                    "  This iPhone already has {} sideloaded apps, so Apple will probably refuse with a free account.",
                    plan::FREE_APP_LIMIT
                );
            }
            !full
        }
        Outcome::SecondCopy(copies) => {
            println!("  WARNING: a copy signed another way is already on the iPhone:");
            for copy in copies {
                println!("    - {} {} ({})", copy.name, copy.version, copy.id);
            }
            println!("  This would add a second, empty app. The existing one and its data stay.");
            false
        }
    };
    if unattended {
        if let Some(reason) = stop {
            bail!("Stopped before changing anything: {reason}");
        }
        return Ok(true);
    }
    Ok(Confirm::new()
        .with_prompt("  Continue?")
        .default(safe)
        .interact()?)
}

fn explain_install(error: plume_utils::Error) -> anyhow::Error {
    let text = error.to_string();
    let error = anyhow!(error);
    if text.contains("maximum number") || text.contains("MaximumNumber") {
        error.context(
            "The iPhone already has the most apps a free Apple ID allows. Remove one first",
        )
    } else {
        error.context("The iPhone refused the app. Anything already installed was left as it was")
    }
}

fn entitlements(bundle: &Bundle) -> Result<Option<plist::Dictionary>> {
    let name = bundle
        .get_executable()
        .context("The app has no main program")?;
    Ok(MachO::new(bundle.bundle_dir().join(name))?
        .entitlements()
        .clone())
}

fn is_ipa(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ipa"))
}

fn list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let items: Vec<_> = items.collect();
    if items.is_empty() {
        "nothing special".into()
    } else {
        items.join(", ")
    }
}

/// An IPA copied to a temporary folder, which is deleted when this is dropped.
struct Staged {
    package: Option<Package>,
    name: String,
    source_id: String,
    version: String,
    build: String,
}

impl Staged {
    fn open(ipa: &Path) -> Result<Self> {
        if !ipa.is_file() {
            bail!("There is no file at {}", ipa.display());
        }
        let package = Package::new(ipa.to_path_buf())
            .with_context(|| format!("{} is not a readable IPA", ipa.display()))?;
        Ok(Self {
            name: package.get_name().unwrap_or_else(|| "App".into()),
            source_id: package
                .get_bundle_identifier()
                .context("The app has no bundle ID")?,
            version: package.get_version().unwrap_or_default(),
            build: package.get_build_version().unwrap_or_default(),
            package: Some(package),
        })
    }

    fn label(&self) -> String {
        format!("{} {} (build {})", self.name, self.version, self.build)
    }

    fn unpack(&self) -> Result<Bundle> {
        let package = self
            .package
            .as_ref()
            .context("The app was already removed")?;
        Ok(package.get_package_bundle()?)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(package) = self.package.take() {
            package.remove_package_stage();
        }
    }
}
