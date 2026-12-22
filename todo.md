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
   - Before 2026-12-26, prove the slimmed-down engine: reinstall Music App with Choose IPA. The picker,
     the tray icon's click and the "No iPhone found" message work; still untried are drag and drop
     and the tray icon's right-click menu.

## Later

- `chrono` is no longer maintained but has no known hole. The signing code and its libraries use it;
  replace it only if a real problem appears.

## Open questions

- Can the Mac identity be generated on this PC instead of by a public server? Unproven on Windows
  ARM64.
- How long does Apple keep a saved sign-in valid? Renewal depends on it.
