# Plan

1. **Prove the engine** — done: Music App updated over Wi-Fi and kept its data.
2. **HealthKit** — install FlowState over the copy Impactor signed.
   - Gate: Apple Health access and all data survive. Back up FlowState first.
3. **Renewal** — renew in the background before the seven days end, with a clear alert on failure,
   and a proper window (mockups first).
   - The iPhone can drop off Wi-Fi while unlocked, so keep retrying and alert days before expiry.
   - Gate: FlowState and Music App each complete a real renewal. Only then retire Impactor and
     Sideloadly.

## Later

- Security alerts left from the engine's dependencies: `rsa` and `xmas-elf` need a major upgrade;
  `zip` 2 is only reachable through notarizing, which this app never does.

## Open questions

- Can the Mac identity be generated on this PC instead of by a public server? Unproven on Windows
  ARM64.
- How long does Apple keep a saved sign-in valid? Renewal depends on it.
