# Linux packages

Download the x86_64 DEB or RPM and `CoreInfra-Wizard-linux.asc` from the same
[Wizard release](https://github.com/CoreInfraAI/wizard/releases). Stable and
development releases use separate keys. Check that the file contains just one
primary key and compare its full fingerprint with a trusted copy before importing
it. Each release lists its expected fingerprint.

```sh
gpg --show-keys --with-fingerprint CoreInfra-Wizard-linux.asc
```

## RPM

Import the verified key once on each machine, including machines with an earlier
Wizard installation. RPM trusts this key system-wide. Automatic updates use
`rpm -U` and need the same trust as a manual installation.

```sh
sudo rpmkeys --import CoreInfra-Wizard-linux.asc
rpmkeys --checksig --verbose CoreInfra-Wizard-linux-amd64.rpm
```

Check that the signature and digests report `OK` and that the key ID in the
signature lines matches the end of the verified fingerprint, since RPM accepts
any key it already trusts. Then install the RPM with your distribution's
package manager. Repeat the import if you switch to a channel with a different
key or the signing key changes.

## DEB

The DEB contains a `debsigs` OpenPGP origin signature. Many installations of
`dpkg` skip per-package signature verification by default. Use GnuPG and `ar`
from binutils to check the archive layout and verify all three signed members
without changing your system keyrings.

```sh
(
set -eu
deb=CoreInfra-Wizard-linux-amd64.deb
test "$(ar t "$deb")" = "$(printf '%s\n' debian-binary control.tar.gz data.tar.gz _gpgorigin)"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
gpg --dearmor --output "$work/key.gpg" CoreInfra-Wizard-linux.asc
ar p "$deb" _gpgorigin > "$work/origin.sig"
ar p "$deb" debian-binary control.tar.gz data.tar.gz |
    gpgv --keyring "$work/key.gpg" "$work/origin.sig" -
)
```

After a good signature, install the DEB with your package manager.

## Proxy lifecycle

Both packages install a systemd user unit. At login, users with a Wizard config
start the service, which exits without binding if no proxy or media consumer is
enabled. The GUI can stay closed. Final removal clears Wizard's active GNOME
HTTP and HTTPS endpoints in each running user session before stopping its
service. Upgrades leave proxy settings intact.

## Release signing

Use a persistent OpenPGP v4 key with a signing-capable RSA primary key for
each release channel. Configure these GitHub Actions settings for stable
releases and use the `DEV_` prefix for the corresponding development settings.

| Setting | Kind | Value |
| --- | --- | --- |
| `LINUX_SIGNING_PRIVATE_KEY` | Secret | ASCII-armored output of `gpg --armor --export-secret-keys FINGERPRINT` |
| `LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE` | Secret | Key passphrase |
| `LINUX_SIGNING_KEY_FINGERPRINT` | Variable | Full 40-digit hexadecimal primary fingerprint, without spaces |

After Tauri builds the packages, the Linux release tool uses `rpmsign` and
GnuPG to sign the RPM, embed the DEB origin signature and export the public
key. This keeps the RPM compatible with RPM 4.17 and newer. The tool then
signs the finished packages with the channel's existing Tauri updater key.
The metadata job downloads the draft assets and verifies both layers of
signatures before publishing `latest.json`. Keep the channel key stable so
existing RPM installations continue to trust updates.
