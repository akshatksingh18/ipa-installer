# Plan

1. **Prove the engine** — done: Music App updated over Wi-Fi and kept its data.
2. **HealthKit** — done: FlowState installed over the existing copy; data and Health access survived.
3. **Renewal** — done: FlowState and Music App (now named Encore) each renewed by themselves on both
   iPhones, over Wi-Fi and by cable. Impactor and Sideloadly are no longer needed.
   - Keep Sideloadly closed. Its refresh once put an old Music App over a newer one; that refresh and its
     start with Windows are off. Impactor refreshes nothing.
   - Still untried by hand: dropping an IPA on the window, the tray icon's right-click menu, a full
     install and Try now from the Files page, Go back, and waiting for the night ("Update and renew" is on "At any time").

4. **Put saved data back** — done: Music App got an older copy back over Wi-Fi, opened with its library and
   played a downloaded song. Use it on FlowState only after Akshat agrees.

5. **Second iPhone** — done: a spare one for testing, with both apps. Installs, updates and renewals work
   on both, and the main iPhone's apps, settings and copies stayed intact. Still to see: each iPhone
   renews with the other away.
6. **Stay open during app testing** — built: an iPhone that iphone-control holds is left alone (`setup.md`).
7. **Notice a wrong start** — built (`setup.md`, "Data").

## Later

- Researched 2026-12 for ideas: Sideloadly, AltStore, SideStore, LiveContainer. Their useful parts are
  built. Look again only when one of them has a major release.
- Decided against for now: updating this tool by itself, showing Apple's app ID limits, removing
  extensions, pausing updates, and copying data before unattended updates (the iPhone is awake too
  briefly).

- `chrono` is no longer maintained but has no known hole. The signing code and its libraries use it;
  replace it only if a real problem appears.

## Open questions

- Does the iPhone accept an older build over a newer one? Go back depends on it.
- Can the Mac identity be generated on this PC instead of by a public server? Unproven on Windows
  ARM64.
- How long does Apple keep a saved sign-in valid? Renewal depends on it.
