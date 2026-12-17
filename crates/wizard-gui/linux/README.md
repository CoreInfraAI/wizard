# Linux packages

Download the x86_64 package for your distribution from the
[Wizard releases](https://github.com/CoreInfraAI/wizard/releases).
Open a terminal in the download folder. On default installations you do not
need to import a Wizard key. Local package managers can skip signature checks,
so [verify the first download](#verify-the-first-download) before installing.

## Install

**Fedora** and **CentOS Stream 10** use DNF. CentOS Stream 10 needs EPEL
for WebKitGTK 4.1. If EPEL is missing, run `sudo dnf install epel-release`
first. CentOS Stream 9 lacks this dependency.

```sh
sudo dnf install ./CoreInfra-Wizard-linux-amd64.rpm
```

You can also double-click the RPM if GNOME Software handles local packages.
It may ask for administrator approval before showing the details and label
local packages **Potentially Unsafe**. If Software opens **Explore**, go back
to Files and double-click the RPM again. If it still does not open or you see
**Not authorized**, use the DNF command above.

Fedora may report `skipped OpenPGP checks` for a local file, even when it is
signed. That means DNF did not authenticate this download. If your organization
requires trusted keys for local RPMs, follow its software installation policy.

**Ubuntu** can install the DEB directly when its dependencies are present.

```sh
sudo dpkg -i ./CoreInfra-Wizard-linux-amd64.deb
```

To have APT fetch missing dependencies, use
`sudo apt install ./CoreInfra-Wizard-linux-amd64.deb` instead. If you open
the DEB in Ubuntu App Center, it may label a local file **Unknown publisher**
even when the package is signed.

On either system, open **CoreInfra Wizard** from the applications menu or
run `coreinfra-wizard` in a terminal. GNOME Software may show the package
name `coreinfra-wizard` when you open the downloaded file. After installation,
you can also choose **Installed → CoreInfra Wizard → Open**.

## RPM updates

Wizard checks its updater signature and verifies the new RPM against the public
key installed at `/usr/share/coreinfra-wizard/keys/release.key`. A system dialog
asks an administrator to approve the update. The installer checks the package
name and verifies the RPM again using only Wizard's key. Wizard restarts
automatically. The system RPM keyring stays unchanged.

Cancelling leaves the current version and proxy running. To retry, open the
deferred update in the sidebar and choose **Установить**, or restart Wizard.
If the authorization dialog never appears, launch Wizard from the desktop's
application menu. A remote shell may lack a graphical authentication agent.
If you change channels, the signing key changes, or your old RPM has no bundled
key, verify and install the new package manually once. Also use DNF once to
replace a preview RPM named `core-infra-wizard` with `coreinfra-wizard`.

## Verify the first download

Download `CoreInfra-Wizard-linux.asc` from the same release. Stable and
development releases use separate keys. Check for exactly one primary key
and compare its full fingerprint with a trusted copy for your channel.
Each release lists its expected fingerprint. Stop if they differ.

```sh
gpg --show-keys --with-fingerprint CoreInfra-Wizard-linux.asc
```

### RPM

Use a temporary keyring so only the checked public key can authorize this
package. Check that both the signature and digests report `OK`.

```sh
(
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
gpg --homedir "$work" --batch --import CoreInfra-Wizard-linux.asc
gpg --homedir "$work" --batch --armor --export > "$work/release.key"
rpmkeys --define '_keyring fs' --define "_keyringpath $work" \
    --define '_pkgverify_level all' --checksig --verbose ./CoreInfra-Wizard-linux-amd64.rpm
)
```

### DEB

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

The Linux release tool exports the channel's public key and bundles it into
the RPM. After Tauri builds both packages, the tool uses `rpmsign` and GnuPG
to sign the RPM and embed the DEB origin signature. It checks the bundled
key against the expected public key. The RPM signature works with RPM 4.17
and newer. The tool then signs the finished packages with the channel's
existing Tauri updater key.
The metadata job downloads the draft assets and verifies both layers of
signatures before publishing `latest.json`. Keep the channel key stable so
existing RPM installations continue to trust updates.
