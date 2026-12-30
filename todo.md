# Plan

1. **Prove the engine** — done: Music App updated over Wi-Fi and kept its data.
2. **HealthKit** — done: FlowState installed over the existing copy; data and Health access survived.
3. **Renewal** — renew in the background before the seven days end, with a clear alert on failure,
   and a window. Built from `mockups/window.html`, option A for all four; waiting for the gate.
   - The iPhone leaves the Wi-Fi while locked and returns only briefly, so keep looking and alert days
     before expiry.
   - Gate: FlowState and Music App each complete a real renewal by themselves (`log.txt` in the data
     folder shows it). FlowState has (main iPhone, Wi-Fi); Music App has not. Only then retire Impactor and
     Sideloadly.
   - Keep Sideloadly closed: it still refreshes Music App every four days from an old IPA (0.124.2) and put
     that over a newer build on the main iPhone; the tool put the newer one back 5.5 hours later. It starts
     with Windows, so remove that refresh when retiring it.
   - Still untried by hand: dropping an IPA on the window, the tray icon's right-click menu, a full
     install and Try now from the Files page, Go back, and waiting for the night ("Update and renew" is on "At any time").

4. **Put saved data back** — done: Music App got an older copy back over Wi-Fi, opened with its library and
   played a downloaded song. Use it on FlowState only after Akshat agrees.

5. **Second iPhone** — a spare one for testing. The version that supports it is installed; the main
   iPhone's apps, settings and copies stayed intact.
   - Music App and FlowState install on the spare, with the saved sign-in and certificate, and the
     window asks which iPhone. The main iPhone's apps still open afterwards. Both iPhones also
     updated Music App by themselves, the spare by cable and the main one over Wi-Fi. Next: each iPhone renews with the other
     away.
   - Small fix: a message reads "Music App on iPhone 0.129.1"; put the version before the iPhone.
   - Due by themselves: Music App on 2026-12-31 (spare) and 2027-01-01 (main), FlowState on the spare on
     2027-01-01 (an update moves an app's date). If that fails, renew by hand before 2027-01-04. The version
     before this one is in `dist/previous/` on this PC.
6. **Stay open during app testing** — agreed; build it after the renewals in step 5. While
   iphone-control tests one iPhone, leave that iPhone alone (no looking, updates, renewals or data
   copies) and keep looking after the other one. Both tools can be open at once: an update went
   through on the spare while iphone-control was connected but idle. During taps it is untested. A renewal that
   is nearly too late must still alert.
7. **Notice a wrong start** — build with step 6. Started by an agent's own shell inside the Claude app,
   the tool reads an old private copy of its data (`setup.md`), and Apple then refuses the sign-in.
   It should notice this, change nothing, and say how to start it properly.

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
