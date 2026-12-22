# Setup

## Run

`ipa-installer.exe` is built by GitHub Actions (artifact `ipa-installer-windows-arm64`);
the newest download is kept in the git-ignored `dist/`. It needs
the Apple Devices app and the iPhone on a cable the first time.

| Command | Does |
| --- | --- |
| `ipa-installer` | Full install; lists the IPAs in `Downloads\IPAs` |
| `ipa-installer sign-in` | One-time sign-in and signing certificate; installs nothing |
| `ipa-installer update <ipa>` | Updates an installed app with the saved sign-in, asking nothing. Stops on a new app, second copy, older build or lost permission |
| `ipa-installer check` | Tests the iPhone connection, Apple's sign-in server and the Mac identity, no sign-in |
| `ipa-installer test-sign <ipa>` | Signs a throwaway copy, no Apple ID or iPhone |
| `ipa-installer sign-out` | Forgets the saved sign-in; keeps the signing key |

Before anything reaches the phone it shows whether the install is an update, a new app or a second
copy, and whether Apple allowed Apple Health.

## Data

`%LOCALAPPDATA%\IpaInstaller` (`IPA_INSTALLER_DATA` overrides it): the Apple session and signing key,
encrypted with Windows DPAPI for this Windows user, and the Mac identity state, which is not
encrypted. It cannot be copied to another PC; sign in again there. If Impactor already has a working
certificate, the app offers to reuse its key from `%APPDATA%\PlumeImpactor`.

## Network

Apple's servers, plus one Mac identity server: `mac-ani.jkcoxson.com`, the same one Impactor uses.
Two alternatives are used only after asking. That server never receives the Apple ID or password.

Apple answers 503 before checking the password when it refuses the Mac description we send.
`check` tests this without an account; the description is `CLIENT_INFO` in
`engine/omnisette/src/remote_anisette_v3.rs`.

## Build

Rust 1.98.0, pinned in `build.yml`. Linux runs format, lint and logic tests; `windows-11-arm` runs
the tests, including encrypted storage, and builds the app.
