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

## Later

- Security alerts left from the engine's dependencies: `rsa` and `xmas-elf` need a major upgrade;
  `zip` 2 is only reachable through notarizing, which this app never does.

## Open questions

- Can the Mac identity be generated on this PC instead of by a public server? Unproven on Windows
  ARM64.
- How long does Apple keep a saved sign-in valid? Renewal depends on it.
