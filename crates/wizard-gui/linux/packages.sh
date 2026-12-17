#!/usr/bin/env bash
# Export the channel key before bundling, then sign or verify the finished packages.
set -euo pipefail
export LC_ALL=C
export -n LINUX_SIGNING_PRIVATE_KEY LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE
action=$1
if [[ $action == export-key ]]; then
    public_key=$2
else
    deb=$2 rpm=$3 public_key=$4
fi
deb_members=(debian-binary control.tar.gz data.tar.gz)

# Never use the runner's trusted keys, GPG agent or RPM database.
GNUPGHOME=$(mktemp -d)
export GNUPGHOME
trap 'gpgconf --kill gpg-agent || true; rm -rf "$GNUPGHOME"' EXIT

if [[ $action == sign || $action == export-key ]]; then
    gpg --batch --import <<< "${LINUX_SIGNING_PRIVATE_KEY:?}"
elif [[ $action == verify ]]; then
    gpg --batch --import "$public_key"
else
    exit 2
fi

# Require exactly one primary key, pinned independently of the release assets.
fingerprint=$(gpg --batch --with-colons --fingerprint |
    awk -F: '$1 == "pub" { primary = 1 } $1 == "fpr" && primary { print $10; primary = 0 }')
if [[ $fingerprint != "${LINUX_SIGNING_KEY_FINGERPRINT:?}" ]]; then
    echo "Unexpected Linux package signing key" >&2
    exit 1
fi

if [[ $action == export-key ]]; then
    gpg --batch --armor --export "$fingerprint" > "$public_key"
    exit 0
fi

if [[ $action == sign ]]; then
    # RPM 4.17 rejects the OpenPGP packets from Tauri 2.11.4's built-in
    # signer. Its rpmsign also splits filenames containing spaces.
    cp "$rpm" "$GNUPGHOME/package.rpm"
    (
        cd "$GNUPGHOME"
        rpmsign --define "__gpg /usr/bin/gpg" --define "_gpg_name $fingerprint!" \
            --define "_gpg_digest_algo sha256" \
            --define "_gpg_sign_cmd_extra_args --batch --pinentry-mode loopback --passphrase-fd 3" \
            --addsign package.rpm 3<<< "${LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE-}"
    )
    mv "$GNUPGHOME/package.rpm" "$rpm"

    # debsigs origin signatures cover the concatenated contents of the three
    # archive members. Keep the passphrase off the command line.
    ar p "$deb" "${deb_members[@]}" |
        gpg --batch --pinentry-mode loopback --passphrase-fd 3 \
            --local-user "$fingerprint!" --detach-sign --output "$GNUPGHOME/_gpgorigin" \
            3<<< "${LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE-}"
    ar r "$deb" "$GNUPGHOME/_gpgorigin"
fi

# Check the embedded signature from the finished archive. Older debsigs
# releases do not implement --verify.
if [[ $(ar t "$deb") != "$(printf '%s\n' "${deb_members[@]}" _gpgorigin)" ]]; then
    echo "Unexpected signed DEB archive contents" >&2
    exit 1
fi
ar p "$deb" _gpgorigin > "$GNUPGHOME/origin.sig"
ar p "$deb" "${deb_members[@]}" |
    gpg --batch --verify "$GNUPGHOME/origin.sig" -

# A digest-only check can succeed on an unsigned package with RPM 4 defaults.
# RPM finds armor that GnuPG skips, so import only the key validated above.
gpg --batch --armor --export "$fingerprint" > "$GNUPGHOME/key.asc"
rpmkeys --dbpath "$GNUPGHOME/rpm" --import "$GNUPGHOME/key.asc"
rpmkeys --dbpath "$GNUPGHOME/rpm" --define '_pkgverify_level all' \
    --checksig --verbose "$rpm" | tee "$GNUPGHOME/rpm-check"
grep -Eiq 'signature.*: OK$' "$GNUPGHOME/rpm-check"

# Only the previously installed key may authorize an upgrade. Make sure a
# release cannot strand the next update by omitting or replacing that key.
key_path=/usr/share/coreinfra-wizard/keys/release.key
digest=$(sha256sum "$GNUPGHOME/key.asc")
packaged=$(rpm --dbpath "$GNUPGHOME/rpm" -qp --qf '[%{FILENAMES} %{FILEDIGESTS}\n]' "$rpm" |
    awk '/^\/usr\/share\/coreinfra-wizard\/keys\/.*\.key /')
if [[ $packaged != "$key_path ${digest%% *}" ]]; then
    echo "Expected exactly the channel public key in the Wizard RPM key directory" >&2
    exit 1
fi

# Tauri preserves the build user's file modes in the RPM. A restrictive
# umask can produce a signed package that only root can launch or update.
rpm --dbpath "$GNUPGHOME/rpm" -qp --qf '[%{FILEMODES:perms} %{FILENAMES}\n]' "$rpm" |
    awk '
        $2 == "/usr/bin/coreinfra-wizard" || $2 == "/usr/libexec/coreinfra-wizard-update" {
            if ($1 != "-rwxr-xr-x") bad = 1
        }
        $2 == "/usr/share/coreinfra-wizard/keys/release.key" || $2 ~ /^\/usr\/share\/applications\/.*\.desktop$/ {
            if ($1 != "-rw-r--r--") bad = 1
        }
        bad { print "Unexpected Wizard RPM permissions: " $0 > "/dev/stderr"; exit 1 }
    '
