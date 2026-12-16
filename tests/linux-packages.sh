#!/usr/bin/env bash
# Exercise the real package layouts and signing tools without installing anything.
set -euo pipefail
cd "$(dirname "$0")/../crates/wizard-gui"
work=$(mktemp -d)
export GNUPGHOME="$work/keys" CARGO_TARGET_DIR="$work/target"
trap 'gpgconf --kill gpg-agent || true; rm -rf "$work"' EXIT
mkdir -m 700 "$GNUPGHOME"
unset TAURI_SIGNING_RPM_KEY TAURI_SIGNING_RPM_KEY_PASSPHRASE

target=x86_64-unknown-linux-gnu
release="$CARGO_TARGET_DIR/$target/release"
mkdir -p "$release"
cp /bin/true "$release/wizard"
printf __TAURI_BUNDLE_TYPE_VAR_UNK >> "$release/wizard"
for format in deb rpm; do
    node wizard-ui/node_modules/@tauri-apps/cli/tauri.js bundle --target "$target" --bundles "$format"
done
cp "$release"/bundle/deb/*.deb "$work/unsigned.deb"
cp "$release"/bundle/rpm/*.rpm "$work/unsigned.rpm"
deb="$work/Wizard test.deb"
rpm="$work/Wizard test.rpm"
key="$work/public.asc"
cp "$work/unsigned.deb" "$deb"
cp "$work/unsigned.rpm" "$rpm"

gpg --batch --pinentry-mode loopback --passphrase fixture \
    --quick-generate-key 'Wizard test <fixture@example.invalid>' rsa3072 sign 1d
fingerprint=$(gpg --batch --with-colons --fingerprint | awk -F: '$1 == "fpr" { print $10 }')
export LINUX_SIGNING_KEY_FINGERPRINT="$fingerprint"
secret=$(gpg --batch --pinentry-mode loopback --passphrase fixture --armor --export-secret-keys)
LINUX_SIGNING_PRIVATE_KEY="$secret" LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE=fixture \
    bash linux/packages.sh sign "$deb" "$rpm" "$key"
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
cp "$work/unsigned.rpm" "$work/other.rpm"
LINUX_SIGNING_KEY_FINGERPRINT="$other" LINUX_SIGNING_PRIVATE_KEY="$secret" \
    LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE=fixture \
    bash linux/packages.sh sign "$work/other.deb" "$work/other.rpm" "$work/other.asc"
unset secret
{ cat "$key"; printf ' '; cat "$work/other.asc"; } > "$work/two-keys.asc"
bash linux/packages.sh verify "$deb" "$rpm" "$work/two-keys.asc"
expect_rejection "$deb" "$work/other.rpm" "$work/two-keys.asc"

dpkg-deb --extract "$deb" "$work/deb"
dpkg-deb --control "$deb" "$work/control"
cmp linux/prerm "$work/control/prerm"
rpmkeys --dbpath "$work/rpmdb" --import "$key"
rpm --dbpath "$work/rpmdb" -qp --qf '%{PREUN}' "$rpm" | cmp linux/prerm -
rpm --dbpath "$work/rpmdb" -qpl "$rpm" > "$work/files"
units=/usr/lib/systemd/user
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
