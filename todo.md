# Plan

1. **Prove the engine** — done: Music App updated over Wi-Fi and kept its data.
2. **HealthKit** — done: FlowState installed over the existing copy; data and Health access survived.
3. **Renewal** — renew in the background before the seven days end, with a clear alert on failure,
   and a window. Built from `mockups/window.html`, option A for all four; waiting for the gate.
   - The iPhone leaves the Wi-Fi while locked and returns only briefly, so keep looking and alert days
     before expiry.
   - Gate: FlowState and Music App each complete a real renewal by themselves (`log.txt` in the data
     folder shows it). Impactor may refresh them first, which hides the proof but does no harm. Only then retire Impactor and
     Sideloadly.
   - Still untried by hand: dropping an IPA on the window, the tray icon's right-click menu, a full
     install and Try now from the Files page, Go back, Save data now and Check everything from the window, and waiting for the night ("Update and renew" is on "At any time").

## Later

- Put a saved copy of an app's data back on the iPhone. The most useful next addition, and the
  riskiest: prove it on Music App first.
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
