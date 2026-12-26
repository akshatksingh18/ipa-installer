# Engine

Copied from [Impactor](https://github.com/claration/Impactor) v2.7.3, commit
`2ba32ea43246bd4db0265eb3120d3c72e39f5b22`. Licences: `LICENSE` (MIT) covers everything except
`plume_core` and `apple-codesign-0.29.0`, which are MPL-2.0; each folder keeps its own licence file.

| Folder | Upstream path | Does |
| --- | --- | --- |
| `plume_core` | `crates/plume_core` | Apple sign-in, developer account calls, certificates |
| `plume_utils` | `crates/plume_utils` | Unpacks, renames, signs and installs an app |
| `omnisette` | `3rdparty/omnisette` | The Mac identity Apple expects at sign-in |
| `decompress` | `3rdparty/decompress` | Archive reading |
| `apple-codesign-0.29.0` | `3rdparty/apple-codesign-0.29.0` | Code signing |

## Our changes

- `plume_core`: removed certificate revocation and the plaintext key file. `CertificateIdentity` now
  has `from_saved_key`, `new_key` and `request_new`, matches by key instead of machine name, and no longer
  exports a p12.
- `omnisette`: the server can be chosen; HTTPS certificates are checked (upstream accepted any),
  with Apple's root added for `gsa.apple.com`; requests time out after 30 seconds. Our own Mac
  description replaces the server's, because Apple refuses `macOS;` with HTTP 503. Setting up an
  identity has time limits and retries, and problems return errors instead of panicking.
- `omnisette`: always gets the Mac identity from a server; the local providers and their
  `android-loader` dependency are gone.
- `plume_core`: an app and its widget can create the shared group they both need at the same moment.
- `plume_core`: Apple requests time out after 60 seconds. New keys are made with `rsa` 0.10.
- `plume_utils`: dropped the unused `plume_store` dependency. `Device` can also be reached at its Wi-Fi
  address (`Direct`), kept open by answering its heartbeat, and installing an app or its permission file works either way.
  Pairing over remote services is removed.
- `apple-codesign-0.29.0`: removed docs, tests, test certificates, the command-line program,
  notarizing, remote and YubiKey signing, RSA decryption, elliptic-curve keys and making self-signed
  RSA certificates. Its own unit tests no longer build. This drops `rsa` 0.9, `zip` 2, `p256` and
  `serde_yaml`.
- `decompress`: `zip` raised from 8.6 to 9 and `zstd` to 0.14 for security fixes in unpacking.
- Paths in each `Cargo.toml` follow this folder layout.

Not copied: Impactor's window, command-line app, account store and `plume_gestalt`.
