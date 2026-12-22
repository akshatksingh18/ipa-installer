# Plan

1. **Prove the engine** — sign in and install one IPA from the console app.
   - Gate: Akshat signs in and installs over an existing app, and it opens with its data.
   - The phone's three free slots are full (FlowState, Music App, WHOOP), so update an installed
     app. Start with Music App; FlowState waits for step 2.
2. **HealthKit** — install FlowState over the copy Impactor signed.
   - Gate: Apple Health access and all data survive. Back up FlowState first.
3. **Renewal** — renew in the background before the seven days end, with a clear alert on failure,
   and a proper window (mockups first).
   - Gate: FlowState and Music App each complete a real renewal. Only then retire Impactor and
     Sideloadly.

## Later

- Security alerts left from the engine's dependencies: `rsa` and `xmas-elf` need a major upgrade;
  `zip` 2 is only reachable through notarizing, which this app never does.

## Open questions

- Can the Mac identity be generated on this PC instead of by a public server? Unproven on Windows
  ARM64.
- Music App is signed by Sideloadly. Does its ID on the phone match ours? If not, the app warns and
  would add a second copy.
