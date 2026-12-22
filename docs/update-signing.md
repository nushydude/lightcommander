# Update signing (design, not implemented)

Status: waiting for the owner's decisions at the end (BL-062). No key exists yet.

## What an attacker can do today

The updater (`src/update.rs`) reads `latest.json` from GitHub releases, downloads the exe that it names and checks the SHA-256 that it names. Version, hash and exe all come from the same place, so the hash finds damaged downloads but not deliberate ones. These attackers can run their own code on every computer that accepts the update:

- Someone who can write to the repository's releases: a stolen GitHub session or token, or a workflow job with `contents: write`.
- Someone who can read and change the HTTPS traffic, for example through a root certificate added to the computer. The check that limits download hosts does not help, because they can answer for `github.com` too.

The release workflow now builds with a read-only token, so a bad build dependency can no longer change releases directly. It can still put bad code into the exe while it is being built. **Signing does not solve that.** It proves who released a file, not that the file is good.

## What to sign, and how

**Scheme: ECDSA P-256 with SHA-256.** Windows can verify it through the CNG functions that the updater already uses for hashing, so the app needs no new dependency. Node can create the signatures (`crypto.sign` with `dsaEncoding: 'ieee-p1363'`). Ed25519 is the usual alternative, but it would need a new crate in the app.

**One file.** `latest.json` keeps today's fields for old versions and gets two more:

- `signed`: a string that holds a JSON document with `format`, `version`, `channel`, `url`, `sha256`, `size`, `pub_date` and `notes`.
- `signatures`: a list of `{ key_id, signature }`.

The signature covers the fixed text `LightCommander update v1`, a line break, and then the exact bytes of the `signed` string. The fixed text stops a signature made for another purpose from being accepted here. Signing a string avoids questions about JSON formatting, and one file avoids a mismatch between two downloads during a release. New versions use only what is inside `signed`. They ignore the old fields.

**Replay of an old version.** Version and hash are signed together, and the updater only accepts a version higher than the installed one, so an old signed file cannot cause a downgrade. Two gaps remain:

- An attacker can offer a signed version that is newer than the installed one but not the latest. The app can store the highest version it has seen and refuse anything lower.
- An attacker can hide new versions completely. Only an expiry date in the signed data prevents this, and it would need a new signature every few weeks even without a release. This design leaves expiry out.

The stable feed must also refuse a file whose signed `channel` is `preview`.

## Where the public key sits

It is compiled into the exe as a short list of accepted keys, each with a `key_id`. The list has two entries from the first day: the key in use and a spare one whose private half stays offline. The keys are not read from settings, the registry or the network.

## Where the private key sits

| Option | Protects against | Cost |
|---|---|---|
| A. GitHub secret in a protected environment that needs the owner's approval | Changed release files, a leaked `contents: write` token | Releases stay almost automatic. Someone who takes over the owner's GitHub account can still sign. |
| B. Password-protected file on the owner's computer | The above, and a stolen GitHub account | One manual step for each release. Malware on that computer can copy the key. |
| C. Hardware key (for example a YubiKey), or a key in the computer's TPM | The above, and copying of the key | Same manual step. A hardware key costs money. A TPM key is lost with the computer. |
| D. Cloud key service that GitHub signs in to | Copying of the key, and it keeps a log of each use | A cloud account to look after. Someone who takes over the GitHub account can still sign. |

With B or C the workflow stops at a draft release. The owner runs a script that downloads the draft, checks the hashes against the workflow run, signs, uploads `latest.json` and publishes. The preview channel's file must then also be updated by that script.

**Recommendation: C with a hardware key, or B if buying one is not wanted.** Both keep the key away from GitHub, which is the place this design protects against. A is a fair choice if releases must stay automatic.

Authenticode (a purchased certificate) is a separate matter. It helps with SmartScreen warnings on first download, and could be added later.

## Changing or losing a key

- **Planned change:** ship a version that lists the new key. From then on sign each release with both keys, because some computers skip versions. Remove the old key from the app at once, but keep signing with it for as long as old versions should be able to update.
- **Lost key:** sign with the spare key, and ship a version with a new spare. If both are lost, every user has to download the next version by hand.
- **Stolen key:** ship a version, signed with the spare key, that no longer lists the stolen one. Computers that have not installed it yet stay exposed if the attacker also controls the downloads. There is no way to revoke a key remotely.

## Moving existing installations

Installed versions ignore unknown fields in `latest.json`, so they update to the first version with signature checks exactly as they do today. That one step is as weak as it is now and cannot be improved from outside. The old fields have to stay in the file for as long as such versions exist.

The first version with the check must itself be released with a signed file, and every later release must be signed. From that version on the app fails closed: a missing or wrong signature is an error, never a return to the hash alone. Otherwise an attacker would just leave the signature out.

## Changes in `src/update.rs`

1. Add the key list and a function that verifies a signature with `BCryptImportKeyPair` and `BCryptVerifySignature`. The `windows` crate feature is already enabled.
2. `parse_manifest`: find a signature with a known `key_id`, verify it, and only then parse `signed`. Fill `UpdateInfo` from that alone.
3. `fetch_manifest`: check the signed channel, and the highest version seen (a new field in the settings).
4. `install_update`: check the signed size as well as the hash. The swap of the exe stays the same.
5. Text from the GitHub releases and compare APIs stays unsigned. It is only shown as release notes.
6. Tests with a test key: valid, changed content, wrong key, missing signature, signature of another format, preview file in the stable feed, lower version than seen.

The release side needs a signing script, a check in the publish job that the signature matches the embedded key, and a short written procedure for the owner.

## Decisions for the owner

1. Where does the private key live: A, B, C or D? This also decides whether a release needs a manual step.
2. Is ECDSA P-256 through Windows acceptable, or is Ed25519 with a new dependency preferred?
3. Where is the spare private key kept, and who besides the owner can reach it?
4. Is it acceptable that an attacker could hide new versions, or should signed files expire and be renewed regularly?
5. Must preview builds be signed with the same key, or with one of their own?
6. Which release is the first to require signatures?
