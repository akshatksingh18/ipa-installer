# Setup

## Run

GitHub Actions builds everything (artifact `ipa-installer-windows-arm64`); the newest download is
kept in the git-ignored `dist/`. It needs the Apple Devices app, and the iPhone on a cable the first
time.

**Window:** run `dist\install.ps1` in a normal terminal to install or update it, or with `-Remove` to
remove it. It installs to `%LOCALAPPDATA%\Programs\IPA Installer`, adds a Start menu entry and starts
with Windows as `"IPA Installer.exe" --background`. Closing the window keeps renewal running; Quit
stops it. The PC must be awake to renew.

**Commands**, for `ipa-installer.exe`:

| Command | Does |
| --- | --- |
| `ipa-installer` | Full install; lists the IPAs in `Downloads\IPAs` |
| `ipa-installer sign-in` | One-time sign-in and signing certificate; installs nothing |
| `ipa-installer update <ipa>` | Updates an installed app with the saved sign-in, asking nothing. Stops on a new app, second copy, older build or lost permission |
| `ipa-installer track <ipa>` | Starts renewing an app another tool installed, without reinstalling. Needs the same build and Apple ID |
| `ipa-installer check` | Tests the iPhone connection, Apple's sign-in server and the Mac identity, no sign-in |
| `ipa-installer save-data <app>` | Saves an encrypted copy of a renewed app's data on this PC |
| `ipa-installer crash-reports` | Saves new crash reports of the renewed apps on this PC |
| `ipa-installer export <folder>` | Writes the last saved data of each app there as a zip that is not encrypted |
| `ipa-installer test-sign <ipa>` | Signs a throwaway copy, no Apple ID or iPhone |
| `ipa-installer sign-out` | Forgets the saved sign-in; keeps the signing key |

Before anything reaches the phone it shows whether the install is an update, a new app or a second
copy, and whether Apple allowed Apple Health.

## Renewal

A locked iPhone leaves the Wi-Fi and comes back for only about half a minute at a time, so the window
looks every few seconds while it is away and every minute while it is there. If Apple's device service has not noticed it, the app asks
for it on the Wi-Fi itself and connects directly, with the trust record in `C:\ProgramData\Apple\Lockdown`.
"Renew all now" and the commands wait up to four minutes for it. Both must be on the same network, and Wi-Fi sync must be on for the iPhone. An app is due at 3 days left (or 6, with "Every day");
its saved IPA is signed again and installed over itself. The expiry is read from the iPhone first, so
an app another tool renewed is skipped. After a failure it tries again: iPhone missing, also when it
leaves during the transfer, for an hour (tried as soon as it is back), no internet 30 minutes, refused by Apple or the iPhone 3 hours, sign-in needed
12 hours. Sending an app that gets no answer
starts over after two minutes, longer for a large app. With "Update and renew" set to night, renewals and updates wait for 1 to 6 AM, except for an
app with 2 days left; "Renew all now", Install and Try now never wait. Alerts come at once for a sign-in, otherwise at 2 days left, at most about once a day.
`log.txt` in the data folder shows what happened. Windows' Do Not Disturb hides the alert banner; the
alert then waits in the notification centre.

## New versions

Put a newer IPA of an app that is kept renewed in `Downloads\IPAs`; the window installs it over the
old one, usually within a minute of the iPhone being reachable, and alerts when it is done. The build
number must be higher than the installed one. Other files, new apps and older builds are ignored. A
failed update is retried like a renewal and never holds renewal up. Each app has a switch in
Settings: "Install new versions", or "Only tell me" to be alerted and install it from the Files page.
Files are matched by the bundle ID inside them, never by name; the Files page lists each one with its
app and what happens to it.
Installing an app set to "Only tell me" first asks whether it is backed up and shows when you last said yes.

**From GitHub:** type an app's repository (`owner/name`) in Settings. Every 15 minutes, and when the
Files page opens, the window looks for a newer build and downloads it to `Downloads\IPAs`, where the
rules above apply. It takes:

- the newest release with an IPA; a draft only if its notes say `Checks and build passed.`
- without such releases, the newest unexpired run artifact with the word `ipa` in its name, only from
  a successful run of the repository itself, not of a fork.

Of several IPAs it takes the shortest name (the plain variant). The file must match GitHub's checksum,
be the same app and be a higher build. It replaces its own earlier download, never another file.
It needs [GitHub's `gh`](https://cli.github.com), signed in once with `gh auth login`.

`install.ps1` also puts a shortcut to the app in that folder.

## Looking after apps

- **Save data now** (Settings) copies an app's own files, without caches, files over 32 MB and what is
  locked, up to 256 MB. The last 3 copies are kept, encrypted. It also runs before the backup question
  and before going back. It lacks what an app keeps in Apple Health, iCloud or the keychain, so an
  app's own backup still matters.
- **Put data back** (Settings) replaces an app's files by a saved copy. Close the app first: the iPhone
  does not tell this app whether another one is open. It saves the present data, sends the new files
  to a side folder, reads them back, and stops if the app's data changed meanwhile. Then it replaces
  the files and compares them once more. Files the copy lacks stay. To undo it, put the copy back
  that it saved just before. A copy of a newer version is refused, and so are copies made before
  December 23, 2026, 10 AM, which do not say what they lack.
- **Go back** (Settings) installs the version before the current one over it, after a warning. It appears
  after the first update that this app does. The build you left is not installed by itself again, a
  later one is.
- **Crash reports** of the kept apps are copied when the window visits the iPhone: every 6 hours when
  it is reachable. A crash of the installed version alerts you. The visit also corrects versions and
  expiry dates that another tool changed.
- **History** lists the last 60 renewals, updates, copies, crashes and failures.
- **Check everything** (Settings) tests the iPhone, the 3 app places, Developer Mode, the sign-in,
  Apple's servers, the saved IPAs and GitHub.

A new version of an "Only tell me" app is announced once, also across restarts.

## Several iPhones

Each iPhone's apps have their own version, expiry, alerts, settings, saved IPAs and data copies. An
install asks where the app goes once a second iPhone is there or known; the background never asks and waits for the right one.
What was saved before belongs to the main iPhone, recognised by an app whose expiry matches to the
second; if none matches, "Renew all now" asks. A data copy is refused on any other iPhone.

## While an app is tested

The tool can stay open while iphone-control tests an iPhone. It sees which iPhone is held from the
lock files in `%USERPROFILE%\.local\share\iphone-control\devices`, leaves that one alone (no looks,
updates, renewals, copies or visits), and keeps looking after the others. The page then says "being
tested". Something you start yourself asks first. With 2 days left on a due app, it alerts that the
test holds up renewal. The iPhone counts as tested until iphone-control's daemon ends or switches to
another iPhone, so stop the daemon after a test.

## Data

`%LOCALAPPDATA%\IpaInstaller` (`IPA_INSTALLER_DATA` overrides it).
Commands run by an agent inside the Claude desktop app write to a private copy of it under
`%LOCALAPPDATA%\Packages\Claude_*`, which then hides the real files from that agent. Run commands that
save something in the Terminal panel, or use the window. Start the tool itself there too: started by
the agent's own shell, it says so and ends without changing anything.

- Encrypted with Windows DPAPI for this Windows user: the Apple session, the signing key, copies
  of app data (`copies\`), and the renewed apps, settings and history. They cannot be copied to another PC; sign in again there.
- Not encrypted: the Mac identity state, the last IPA of each app (`ipas\`) and the one before
  (`previous\`), crash reports (`crashes\`, with device details), and `log.txt`, which holds no account
  details.

If Impactor already has a working certificate, the app offers to reuse its key from
`%APPDATA%\PlumeImpactor`.

## Network

Apple's servers, plus one Mac identity server: `mac-ani.jkcoxson.com`, the same one Impactor uses.
Two alternatives are used only after asking. That server never receives the Apple ID or password.
GitHub, only for apps with a repository in Settings; `gh` keeps that sign-in and the app never sees it.

Apple answers 503 before checking the password when it refuses the Mac description we send.
`check` tests this without an account; the description is `CLIENT_INFO` in
`engine/omnisette/src/remote_anisette_v3.rs`.

## Build

Rust 1.98.0, pinned in `build.yml`. Linux runs format, lint and logic tests; `windows-11-arm` lints the
window code in one job and, in another, runs the tests (including encrypted storage) and builds.
`python app/ui/icon.py` redraws the icon files.
