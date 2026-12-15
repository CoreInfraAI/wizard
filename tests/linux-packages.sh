#!/usr/bin/env bash
# Exercise the real package layouts and proxy removal hook without installing anything.
set -euo pipefail
cd "$(dirname "$0")/../crates/wizard-gui"
work=$(mktemp -d)
export CARGO_TARGET_DIR="$work/target"
trap 'rm -rf "$work"' EXIT
unset TAURI_SIGNING_RPM_KEY TAURI_SIGNING_RPM_KEY_PASSPHRASE

target=x86_64-unknown-linux-gnu
release="$CARGO_TARGET_DIR/$target/release"
mkdir -p "$release"
cp /bin/true "$release/wizard"
printf __TAURI_BUNDLE_TYPE_VAR_UNK >> "$release/wizard"
for format in deb rpm; do
    node wizard-ui/node_modules/@tauri-apps/cli/tauri.js bundle --target "$target" --bundles "$format"
done
deb="$work/Wizard test.deb"
rpm="$work/Wizard test.rpm"
cp "$release"/bundle/deb/*.deb "$deb"
cp "$release"/bundle/rpm/*.rpm "$rpm"

dpkg-deb --extract "$deb" "$work/deb"
dpkg-deb --control "$deb" "$work/control"
cmp linux/prerm "$work/control/prerm"
mkdir "$work/rpmdb"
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
