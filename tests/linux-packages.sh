#!/usr/bin/env bash
# Exercise the real package layouts and signing tools without installing anything.
set -euo pipefail
cd "$(dirname "$0")/../crates/wizard-gui"
work=$(mktemp -d)
export GNUPGHOME="$work/keys" CARGO_TARGET_DIR="$work/target"
trap 'gpgconf --kill gpg-agent || true; rm -rf "$work"' EXIT
mkdir -m 700 "$GNUPGHOME"
unset TAURI_SIGNING_RPM_KEY TAURI_SIGNING_RPM_KEY_PASSPHRASE

target=$(rustc --print host-tuple)
release="$CARGO_TARGET_DIR/$target/release"
mkdir -p "$release"
cp /bin/true "$release/coreinfra-wizard"
printf __TAURI_BUNDLE_TYPE_VAR_UNK >> "$release/coreinfra-wizard"
bundle() {
    node wizard-ui/node_modules/@tauri-apps/cli/tauri.js bundle --target "$target" --bundles "$@"
}
bundle_rpm() {
    local key_file=$1
    shift
    bundle rpm --config "$(node -e 'console.log(JSON.stringify({bundle:{linux:{rpm:{files:{
        "/usr/share/coreinfra-wizard/keys/release.key":process.argv[1]
    }}}}}))' "$key_file")" "$@"
}
bundle deb
cp "$release"/bundle/deb/*.deb "$work/unsigned.deb"
deb="$work/Wizard test.deb"
rpm="$work/Wizard test.rpm"
key="$work/public.asc"
cp "$work/unsigned.deb" "$deb"

gpg --batch --pinentry-mode loopback --passphrase fixture \
    --quick-generate-key 'Wizard test <fixture@example.invalid>' rsa3072 sign 1d
fingerprint=$(gpg --batch --with-colons --fingerprint | awk -F: '$1 == "fpr" { print $10 }')
export LINUX_SIGNING_KEY_FINGERPRINT="$fingerprint"
secret=$(gpg --batch --pinentry-mode loopback --passphrase fixture --armor --export-secret-keys)
LINUX_SIGNING_PRIVATE_KEY="$secret" bash linux/packages.sh export-key "$key"
bundle_rpm "$key"
cp "$release"/bundle/rpm/*.rpm "$work/unsigned.rpm"
cp "$work/unsigned.rpm" "$rpm"
LINUX_SIGNING_PRIVATE_KEY="$secret" LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE=fixture \
    bash linux/packages.sh sign "$deb" "$rpm" "$key"
# A valid signature cannot make a root-only desktop install usable.
cp "$key" "$work/private-mode.asc"
chmod 600 "$work/private-mode.asc"
bundle_rpm "$work/private-mode.asc"
cp "$release"/bundle/rpm/coreinfra-wizard-*.rpm "$work/private-mode.rpm"
cp "$work/unsigned.deb" "$work/private-mode.deb"
if LINUX_SIGNING_PRIVATE_KEY="$secret" LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE=fixture \
    bash linux/packages.sh sign "$work/private-mode.deb" "$work/private-mode.rpm" "$key" \
    > "$work/private-mode.log" 2>&1; then
    echo "Unexpectedly accepted a root-only RPM update key" >&2
    exit 1
fi
grep -Fq 'Unexpected Wizard RPM permissions' "$work/private-mode.log"
# The update helper must reject a different app even with a valid signature.
bundle_rpm "$key" --config '{"productName":"Other App"}'
cp "$release"/bundle/rpm/Other*.rpm "$work/unrelated.rpm"
cp "$work/unsigned.deb" "$work/unrelated.deb"
LINUX_SIGNING_PRIVATE_KEY="$secret" LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE=fixture \
    bash linux/packages.sh sign "$work/unrelated.deb" "$work/unrelated.rpm" "$key"
unset secret
grep -q '^-----BEGIN PGP PUBLIC KEY BLOCK-----' "$key"
bash linux/packages.sh verify "$deb" "$rpm" "$key"

expect_rejection() {
    if bash linux/packages.sh verify "$1" "$2" "${3:-$key}" >"$work/verification.log" 2>&1; then
        echo "Unexpectedly verified $1 and $2" >&2
        exit 1
    fi
}
expect_rejection "$work/unsigned.deb" "$rpm"
expect_rejection "$deb" "$work/unsigned.rpm"
LINUX_SIGNING_KEY_FINGERPRINT=0000000000000000000000000000000000000000 expect_rejection "$deb" "$rpm"
cp "$deb" "$work/corrupt.deb"
printf 'bad payload' > "$work/data.tar.gz"
ar r "$work/corrupt.deb" "$work/data.tar.gz"
expect_rejection "$work/corrupt.deb" "$rpm"
cp "$rpm" "$work/corrupt.rpm"
truncate --size=-1 "$work/corrupt.rpm"
expect_rejection "$deb" "$work/corrupt.rpm"

# RPM finds armor markers anywhere, GnuPG only at the start of a line. A second
# key hidden that way must not make RPM trust packages it signed.
gpg --batch --pinentry-mode loopback --passphrase fixture \
    --quick-generate-key 'Wizard other <other@example.invalid>' rsa3072 sign 1d
other=$(gpg --batch --with-colons --fingerprint |
    awk -F: -v pinned="$fingerprint" '$1 == "fpr" && $10 != pinned { print $10 }')
secret=$(gpg --batch --pinentry-mode loopback --passphrase fixture --armor --export-secret-keys "$other")
cp "$work/unsigned.deb" "$work/other.deb"
LINUX_SIGNING_KEY_FINGERPRINT="$other" LINUX_SIGNING_PRIVATE_KEY="$secret" \
    bash linux/packages.sh export-key "$work/other.asc"
bundle_rpm "$work/other.asc"
cp "$release"/bundle/rpm/coreinfra-wizard-*.rpm "$work/other.rpm"
LINUX_SIGNING_KEY_FINGERPRINT="$other" LINUX_SIGNING_PRIVATE_KEY="$secret" \
    LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE=fixture \
    bash linux/packages.sh sign "$work/other.deb" "$work/other.rpm" "$work/other.asc"
# A correctly signed build must still fail if it would replace its own update
# key with a different channel's key.
cp "$work/unsigned.deb" "$work/mismatch.deb"
cp "$work/unsigned.rpm" "$work/mismatch.rpm"
if LINUX_SIGNING_KEY_FINGERPRINT="$other" LINUX_SIGNING_PRIVATE_KEY="$secret" \
    LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE=fixture \
    bash linux/packages.sh sign "$work/mismatch.deb" "$work/mismatch.rpm" "$work/other.asc" \
    > "$work/mismatch.log" 2>&1; then
    echo "Unexpectedly signed an RPM with a mismatched update key" >&2
    exit 1
fi
grep -Fq 'Expected exactly the channel public key' "$work/mismatch.log"
unset secret
{ cat "$key"; printf ' '; cat "$work/other.asc"; } > "$work/two-keys.asc"
bash linux/packages.sh verify "$deb" "$rpm" "$work/two-keys.asc"
expect_rejection "$deb" "$work/other.rpm" "$work/two-keys.asc"

# The machine's normal RPM database may trust other publishers. Even then,
# only the key installed with Wizard may authorize a Wizard update.
rpmkeys --dbpath "$work/machine-db" --import "$work/other.asc"
rpmkeys --dbpath "$work/machine-db" --define '_pkgverify_level all' --checksig "$work/other.rpm"
mkdir "$work/keys-installed"
cp "$key" "$work/keys-installed/release.key"
sed -e "s|^keydir=.*|keydir=$work/keys-installed|" \
    -e "s|^/usr/bin/rpm |/usr/bin/rpm --dbpath $work/machine-db --test --nodeps |" \
    linux/update-rpm > "$work/update-rpm"
grep -q -- '--test --nodeps' "$work/update-rpm"
sh "$work/update-rpm" < "$rpm"
if sh "$work/update-rpm" --nosignature < "$rpm"; then
    echo "The update helper accepted extra arguments" >&2
    exit 1
fi
if sh "$work/update-rpm" < /dev/null; then
    echo "The update helper accepted a non-regular input" >&2
    exit 1
fi
# RPM can otherwise treat a text file as a list of packages to install.
cp "$rpm" "$work/valid.rpm"
printf '%s\n' "$work/valid.rpm" > "$work/manifest.rpm"
for invalid in unsigned other corrupt unrelated manifest; do
    if sh "$work/update-rpm" < "$work/$invalid.rpm"; then
        echo "RPM accepted an invalid update ($invalid)" >&2
        exit 1
    fi
done
mv "$work/keys-installed/release.key" "$work/removed.key"
if sh "$work/update-rpm" < "$rpm"; then
    echo "The update helper accepted a package without its installed key" >&2
    exit 1
fi

dpkg-deb --extract "$deb" "$work/deb"
dpkg-deb --control "$deb" "$work/control"
cmp linux/prerm "$work/control/prerm"
rpmkeys --dbpath "$work/rpmdb" --import "$key"
rpm --dbpath "$work/rpmdb" -qp --qf '%{NAME}\n' "$rpm" | grep -Fx coreinfra-wizard
rpm --dbpath "$work/rpmdb" -qp --obsoletes "$rpm" | grep -Fx core-infra-wizard
test "$(dpkg-deb -f "$deb" Package)" = coreinfra-wizard
test "$(dpkg-deb -f "$deb" Recommends)" = pkexec
for field in Conflicts Replaces Provides; do
    test "$(dpkg-deb -f "$deb" "$field")" = core-infra-wizard
done
test -x "$work/deb/usr/bin/coreinfra-wizard"
test -x "$work/deb/usr/bin/wizard"
cmp linux/wizard "$work/deb/usr/bin/wizard"
desktop=/usr/share/applications/coreinfra-wizard.desktop
metainfo=/usr/share/metainfo/ai.coreinfra.wizard.metainfo.xml
grep -Fq '<name>CoreInfra Wizard</name>' "$work/deb$metainfo"
grep -Fq '<pkgname>coreinfra-wizard</pkgname>' "$work/deb$metainfo"
grep -Fq "<launchable type=\"desktop-id\">${desktop##*/}</launchable>" "$work/deb$metainfo"
for line in 'Name=CoreInfra Wizard' 'Exec=coreinfra-wizard' 'Icon=coreinfra-wizard' 'StartupWMClass=coreinfra-wizard'; do
    grep -Fx "$line" "$work/deb$desktop"
done
rpm --dbpath "$work/rpmdb" -qp --qf '%{SUMMARY}\n' "$rpm" | grep -Fx 'Connect your AI agents to CoreInfra'
dpkg-deb -f "$deb" Description | grep -Fx 'Connect your AI agents to CoreInfra'
rpm --dbpath "$work/rpmdb" -qp --qf '%{PREUN}' "$rpm" | cmp linux/prerm -
rpm --dbpath "$work/rpmdb" -qpl "$rpm" > "$work/files"
grep -Fx '/usr/share/coreinfra-wizard/keys/release.key' "$work/files"
grep -Fx '/usr/share/polkit-1/actions/ai.coreinfra.wizard.update.policy' "$work/files"
rpm --dbpath "$work/rpmdb" -qp --qf '[%{FILENAMES} %{FILEMODES:perms}\n]' "$rpm" > "$work/modes"
grep -Fx '/usr/libexec/coreinfra-wizard-update -rwxr-xr-x' "$work/modes"
grep -Fx '/usr/bin/coreinfra-wizard -rwxr-xr-x' "$work/modes"
rpm --dbpath "$work/rpmdb" -qpR "$rpm" | grep -Fx /usr/bin/pkexec
units=/usr/lib/systemd/user
# Both packages must ship identical desktop metadata, icons and proxy units.
rpm --dbpath "$work/rpmdb" -qp --qf '[%{FILENAMES} %{FILEDIGESTS}\n]' "$rpm" > "$work/digests"
for file in "$desktop" "$metainfo" /usr/share/icons/hicolor/128x128/apps/coreinfra-wizard.png "$units/wizard-proxy.service"; do
    digest=$(sha256sum "$work/deb$file")
    grep -Fx "$file ${digest%% *}" "$work/digests"
done
grep -Fx 'ExecStart=/usr/bin/coreinfra-wizard --proxy' "$work/deb$units/wizard-proxy.service"
for file in wizard-proxy.service default.target.d/wizard-proxy.conf; do
    grep -Fx "$units/$file" "$work/files"
    cmp "linux/${file##*/}" "$work/deb$units/$file"
done
grep -Fx 'Wants=wizard-proxy.service' "$work/deb$units/default.target.d/wizard-proxy.conf"

# Simulate an active session with real GSettings backed by a disposable keyfile.
runtime="$work/run/user/$(id -u)"
mkdir -p "$runtime/systemd" "$work/run/systemd/system" "$work/bin"
node -e 'require("net").createServer().listen(process.argv[1], () => process.exit())' "$runtime/bus"
ln -s "$runtime/bus" "$runtime/systemd/private"
sed "s|/run/|$work/run/|g" "$work/control/prerm" > "$work/prerm"
export GSETTINGS_BACKEND=keyfile XDG_CONFIG_HOME="$work/config" PATH="$work/bin:$PATH"
cat > "$work/bin/runuser" <<'EOF'
#!/bin/sh
[ "$1 $2 $3" = "-u $(id -un) --" ] || exit 1
shift 3
exec "$@"
EOF
cat > "$work/bin/systemctl" <<'EOF'
#!/bin/sh
set -eu
[ "$*" = "--user --no-ask-password stop wizard-proxy.service" ]
[ "$(gsettings get org.gnome.system.proxy.http host)" = "''" ]
touch "$XDG_RUNTIME_DIR/stopped"
EOF
chmod +x "$work/bin/"*

proxy=org.gnome.system.proxy
gsettings set "$proxy" mode manual
gsettings set "$proxy.http" port 33787
gsettings set "$proxy.http" host 127.0.0.1
gsettings set "$proxy.https" port 8080
gsettings set "$proxy.https" host 127.0.0.1
sh "$work/prerm" 1
sh "$work/prerm" upgrade
test ! -e "$runtime/stopped"
test "$(gsettings get "$proxy.http" host)" = "'127.0.0.1'"
sh "$work/prerm" 0
test -e "$runtime/stopped"
test "$(gsettings get "$proxy.https" host)" = "'127.0.0.1'"
test "$(gsettings get "$proxy" mode)" = "'manual'"
gsettings set "$proxy.https" port 33787
gsettings set "$proxy.https" host foreign.example
sh "$work/prerm" remove
test "$(gsettings get "$proxy.https" host)" = "'foreign.example'"
gsettings set "$proxy.https" host 127.0.0.1
gsettings set "$proxy" mode auto
sh "$work/prerm" remove
test "$(gsettings get "$proxy" mode)" = "'auto'"
test "$(gsettings get "$proxy.https" host)" = "'127.0.0.1'"
gsettings set "$proxy" mode manual

# Simulate dconf failing to commit despite gsettings reporting success.
rm "$runtime/stopped"
cat > "$work/bin/gsettings" <<'EOF'
#!/bin/sh
[ "$1" != set ] || exit 0
exec /usr/bin/gsettings "$@"
EOF
chmod +x "$work/bin/gsettings"
if sh "$work/prerm" 0 2>"$work/failed-write"; then
    echo "Removal continued with a live Wizard proxy setting" >&2
    exit 1
fi
grep -Fq "Could not clear Wizard's GNOME https proxy" "$work/failed-write"
test ! -e "$runtime/stopped"
rm "$work/bin/gsettings"
sh "$work/prerm" remove
test -e "$runtime/stopped"
test "$(gsettings get "$proxy.https" host)" = "''"
