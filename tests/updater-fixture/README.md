# Native automatic updater test

`python tests/updater-fixture/run.py` builds two versions of an isolated Tauri
application and exercises Wizard's production background updater. The fixture has
its own application identifier and never initializes Wizard's settings or proxy
service. Official release builds do not enable the `updater-e2e` feature.

The test uses a new temporary signing key and a loopback release server. It first
serves a corrupted package with the genuine signature and checks that the old
application remains running and unchanged. It then serves the valid package and
waits for the automatic retry, native installation and restart. It verifies the
new compiled version, changed executable, new PID, preserved arguments and a
successful update check from the new process. No frontend or update IPC commands
are used. Reports and build logs are saved in `target/updater-e2e-reports`;
temporary signing keys are deleted and never uploaded.

GitHub Actions runs this on macOS (`.app.tar.gz`), Windows (per-user NSIS) and Linux
(DEB). The separate [Linux package tests](../linux-packages.sh) exercise the
RPM update helper and signature checks. Linux and Windows fixture runs are
restricted to ephemeral GitHub runners because their installers register the
fixture with the OS. The Linux job grants the runner permission to run `dpkg`
through polkit so the real Tauri installer can proceed without an interactive
password. macOS runs locally in a disposable application directory.

Prerequisites: the repository's Rust toolchain, Node.js, Python 3.11+ and `npm ci`
in `crates/wizard-gui/wizard-ui`. Linux also needs the native Tauri dependencies,
Xvfb, a D-Bus session and polkit as configured in
`.github/workflows/automatic-updater.yml`. The CI matrix covers the three operating
systems on their native hosted runners; it does not emulate other architectures.
