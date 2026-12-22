# IPA Installer

Akshat's own Windows ARM64 app for installing personal IPAs, including HealthKit apps, with a free
Apple ID. It is built on Impactor's code and is meant to replace Impactor and Sideloadly.

**Status:** Steps 1 and 2 are done: Music App (Wi-Fi) and FlowState (cable) were updated in place and
kept their data and Apple Health access. Next is step 3, renewal and a window, starting with mockups.
Keep Impactor and Sideloadly in use until its gate passes.

## Files

- `todo.md` — read before planning work: the steps, their gates and open questions.
- `setup.md` — read before building, running or changing CI: commands, data locations, sources.
- `app/` — our code; `build.rs` stops Windows asking for administrator rights. `main.rs` is the install flow, `plan.rs` the tested decisions, `phone.rs` the
  iPhone, `apple.rs` sign-in and certificates, `store.rs` encrypted storage.
- `mockups/` — [its CLAUDE.md](mockups/CLAUDE.md); read before building any screen.
- `engine/` — code copied from Impactor; `engine/README.md` records the source and every change.
- `.github/workflows/build.yml` — tests and the Windows ARM64 build.

## Working agreement

- Never add code that revokes a certificate without Akshat confirming the named certificate first;
  revoking breaks apps signed by Impactor or Sideloadly. The engine has no revoke call today.
- Only Akshat types the Apple password and 2FA codes. Never save the password, print a token, or
  turn on the engine's debug logs with a real account: they include Apple's replies.
- Until renewal is proven, update FlowState only after Akshat has backed it up and agreed.
- Keep the signed ID rule `<bundle id>.<team id>`. Installing over an existing app and keeping its
  data depends on it.
- List any change under `engine/` in `engine/README.md`, and keep the licence files.
- A window or other interface needs mockups that Akshat picks from first.
- The GitHub repo is public (free builds). Before a push, check for personal data: no IPAs, keys,
  account or device details, or sign-in output.
- Build and test on GitHub Actions; this laptop has no compiler for the engine's C code.
- Index every new file here in the same edit.
