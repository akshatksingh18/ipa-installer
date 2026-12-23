//! The command line.

use std::io::{IsTerminal, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use dialoguer::{Input, Select};

use ipa_installer::host::{SharedHost, Terminal};
use ipa_installer::install::{self, Mode, is_ipa};
use ipa_installer::store::Store;
use ipa_installer::{apple, choose_tls, github, phone, worker};

const HELP: &str = "\
IPA Installer: installs an IPA on your iPhone with your own Apple ID.

  ipa-installer [file.ipa]        install (asks for the file when none is given)
  ipa-installer update <ipa>      update an installed app without asking anything
  ipa-installer track <ipa>       keep an app renewed that is already installed
  ipa-installer sign-in           sign in once and set up signing; nothing is installed
  ipa-installer check             test the iPhone connection and the way to Apple, no sign-in
  ipa-installer save-data <app>   save an encrypted copy of a renewed app's data on this PC
  ipa-installer crash-reports     save new crash reports of the renewed apps on this PC
  ipa-installer export <folder>   write the last saved data of each app there, not encrypted
  ipa-installer test-sign <ipa>   unpack and sign a throwaway copy; no Apple ID, no iPhone
  ipa-installer sign-out          forget the saved Apple sign-in on this PC";

fn main() {
    // Shown instead of a Rust backtrace; engine code can panic on an unexpected Apple reply.
    std::panic::set_hook(Box::new(|info| {
        eprintln!("\nUnexpected problem: {info}");
    }));
    choose_tls();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let runtime = tokio::runtime::Runtime::new().expect("could not start");
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| match words.as_slice() {
        // These bring their own runtime.
        ["save-data", name] => save_data(name),
        ["crash-reports"] => crash_reports(),
        _ => runtime.block_on(run(&words)),
    }))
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

async fn run(args: &[&str]) -> Result<()> {
    let host: SharedHost = Arc::new(Terminal);
    match args {
        [] => {
            let ipa = pick_ipa()?;
            install(&host, &ipa, Mode::Ask).await
        }
        ["update", ipa] => install(&host, Path::new(ipa), Mode::Update).await,
        ["track", ipa] => {
            let store = Store::open()?;
            let _lock = store.lock()?;
            let app = install::track(&store, host.as_ref(), Path::new(ipa)).await?;
            println!("  {} will be kept renewed.", app.name);
            Ok(())
        }
        ["sign-in"] => sign_in(&host).await,
        ["check"] => check().await,
        ["export", folder] => export(Path::new(folder)),
        ["test-sign", ipa] => install::test_sign(Path::new(ipa)).await,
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
        [ipa] if is_ipa(Path::new(ipa)) => install(&host, Path::new(ipa), Mode::Ask).await,
        _ => {
            println!("{HELP}");
            Ok(())
        }
    }
}

async fn install(host: &SharedHost, ipa: &Path, mode: Mode) -> Result<()> {
    let store = Store::open()?;
    let _lock = store.lock()?;
    if install::install(&store, host, ipa, mode).await?.is_some() {
        println!("\nDone.");
    }
    Ok(())
}

async fn sign_in(host: &SharedHost) -> Result<()> {
    let store = Store::open()?;
    let _lock = store.lock()?;
    println!("Apple ID");
    let (session, account) = apple::sign_in(&store, host.as_ref()).await?;
    println!("Signing certificate");
    apple::certificate(&store, host.as_ref(), &session, &account.team_id).await?;
    println!("Ready. Updates can now run without asking for anything.");
    Ok(())
}

fn save_data(name: &str) -> Result<()> {
    let store = Store::open()?;
    let apps = store.memory()?.apps;
    let app = apps
        .iter()
        .find(|app| app.name.eq_ignore_ascii_case(name))
        .with_context(|| format!("{name} is not one of the renewed apps"))?;
    worker::save_data(&store, &Terminal, app).map(drop)
}

fn crash_reports() -> Result<()> {
    let store = Store::open()?;
    let crashes = worker::save_crashes(&store, &Terminal)?;
    println!("  {} new crash reports.", crashes.len());
    for crash in crashes {
        println!("    - {} build {}", crash.id, crash.build);
    }
    Ok(())
}

/// Writes the newest copy of each app's data as a plain zip file.
fn export(folder: &Path) -> Result<()> {
    let store = Store::open()?;
    for app in store.memory()?.apps {
        let Some((at, zip)) = store.last_copy(&app.source_id)? else {
            println!("  {}: nothing saved yet", app.name);
            continue;
        };
        let file = folder.join(github::safe_name(&format!("{} {at}.zip", app.name)));
        std::fs::write(&file, zip)?;
        println!("  {}: {}", app.name, file.display());
    }
    Ok(())
}

async fn check() -> Result<()> {
    println!("iPhone");
    let phones = phone::connected().await?;
    if phones.is_empty() {
        println!("  No iPhone found by cable or Wi-Fi.");
    }
    for phone in &phones {
        if let Err(error) = describe(phone).await {
            println!("  {}: {error:#}", phone.name);
        }
    }
    println!("Wi-Fi without Apple's device service");
    let direct = phone::on_wifi().await;
    if direct.is_empty() {
        println!("  No trusted iPhone answered.");
    }
    for phone in &direct {
        match phone::installed_apps(phone).await {
            Ok(apps) => println!("  {} answers, with {} apps.", phone.name, apps.len()),
            Err(error) => println!("  {}: {error:#}", phone.name),
        }
    }
    println!("Apple sign-in (no account used)");
    apple::check_sign_in(&Store::open()?, &Terminal).await
}

async fn describe(phone: &plume_utils::Device) -> Result<()> {
    let apps = phone::installed_apps(phone).await?;
    println!(
        "  {} is connected by {}.",
        phone.name,
        if phone::is_on_cable(phone) {
            "cable"
        } else {
            "Wi-Fi"
        }
    );
    let expiries = phone::expiries(phone).await.unwrap_or_else(|error| {
        println!("  The iPhone did not say when its apps expire ({error:#}).");
        Default::default()
    });
    let now = ipa_installer::now();
    let mut sideloaded: Vec<_> = apps.iter().filter(|a| a.sideloaded).collect();
    sideloaded.sort_by_key(|a| a.name.to_lowercase());
    println!("  Sideloaded apps: {}", sideloaded.len());
    for app in sideloaded {
        let left = expiries
            .get(&app.id)
            .map(|expires| format!(", {}", ipa_installer::renew::left_text(*expires, now)))
            .unwrap_or_default();
        println!(
            "    - {} {} (build {}){left}",
            app.name, app.version, app.build
        );
    }
    match phone::running(phone).await {
        Ok(names) => {
            let open = apps
                .iter()
                .filter(|a| a.sideloaded && names.contains(&a.program));
            let open: Vec<_> = open.map(|a| a.name.as_str()).collect();
            println!("  Programs running: {}", names.len());
            println!("  Sideloaded apps open: {}", open.join(", "));
        }
        Err(error) => println!("  The iPhone did not say which apps are open ({error:#})."),
    }
    match phone::developer_mode(phone).await {
        Some(true) => println!("  Developer Mode is on."),
        Some(false) => println!("  Developer Mode is off."),
        None => {}
    }
    Ok(())
}

/// Offers the IPAs staged in Downloads\IPAs, newest first, or a typed path.
fn pick_ipa() -> Result<PathBuf> {
    let mut files: Vec<PathBuf> = ipa_installer::inbox::folder()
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
