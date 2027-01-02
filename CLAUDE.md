# IPA Installer

Akshat's own Windows ARM64 app for installing personal IPAs, including HealthKit apps, with a free
Apple ID. It is built on Impactor's code and replaces Impactor and Sideloadly.

**Status:** In daily use. It keeps FlowState and Music App (shown as Encore on the iPhone) renewed on two
iPhones by itself, by cable and over Wi-Fi, with their data and Apple Health access kept. It downloads
new builds of both from GitHub and installs them, except FlowState on the main iPhone, which is only announced and asks about a
backup first. It saves app data (proven with both) and puts it back (proven with Music App). It leaves an iPhone alone
while iphone-control tests it. Built but untried: going back a version and collecting a real crash
report. Sideloadly stays closed (reason in `todo.md`).

## Files

- `todo.md` — read before planning work: the steps, their gates and open questions.
- `setup.md` — read before building, running or changing CI: commands, data locations, sources.
- `app/` — our code; `build.rs` stops Windows asking for administrator rights. In `app/src/`:
  `install.rs` is the one install flow, `plan.rs` and `renew.rs` the tested decisions, `phone.rs` the
  iPhone, `iphones.rs` which iPhone is which (the main one has an empty mark, so what was saved for it
  keeps its names), `direct.rs` finds it on Wi-Fi without Apple's device service, `inbox.rs` matches the IPAs in `Downloads\IPAs` to apps and finds newer ones, `copy.rs` saves an app's data, `restore.rs` puts a copy back, `crashes.rs` collects crash reports, `github.rs` downloads new builds there (read-only, through `gh`), `apple.rs` sign-in and certificates, `store.rs` encrypted storage, `testing.rs` whether iphone-control holds an iPhone, `host.rs` how the flow
  asks a person, `main.rs` the commands. `worker.rs` renews in the background, `view.rs` is what it
  and the window exchange, `window.rs` the window, tray icon and alerts
  (`bin/ipa-installer-app.rs` starts it). `app/ui/` holds the page and the icon with its script.
- `install.ps1` — installs or removes the window on this PC; ships with each build.
- `mockups/` — [its CLAUDE.md](mockups/CLAUDE.md); read before building any screen.
- `engine/` — code copied from Impactor; `engine/README.md` records the source and every change.
- `.github/workflows/build.yml` — tests and the Windows ARM64 build.

## Working agreement

- Never add code that revokes a certificate without Akshat confirming the named certificate first;
  revoking breaks apps signed by Impactor or Sideloadly. The engine has no revoke call today.
- Only Akshat types the Apple password and 2FA codes. Never save the password, print a token, or
  turn on the engine's debug logs with a real account: they include Apple's replies.
- Update FlowState on the main iPhone only after Akshat has backed it up and agreed. Its Settings switch
  stays on "Only tell me" until Akshat changes it.
- A copy of an app's data stays in the encrypted data folder: never log what it holds, and write it out
  only with `export`, outside this repository.
- Background work never asks which iPhone and never uses another one than the app's own; only a person
  adds an iPhone. Look up what belongs to an app by `App::key()`, not by its ID, which is the same on
  both iPhones.
- Work on the iPhone's files runs through `worker::reading`; see its comment.
- Keep the signed ID rule `<bundle id>.<team id>`. Installing over an existing app and keeping its
  data depends on it.
- List any change under `engine/` in `engine/README.md`, and keep the licence files.
- A window or other interface needs mockups that Akshat picks from first.
- The GitHub repo is public (free builds). Before a push, check for personal data: no IPAs, keys,
  account or device details, or sign-in output.
- Build and test on GitHub Actions; this laptop has no compiler for the engine's C code.
- Index every new file here in the same edit.
