# Development

## Prerequisites

1. **Rust** via [rustup](https://rustup.rs/). The required Rust version from [`rust-toolchain.toml`](rust-toolchain.toml) is downloaded automatically when you build.
2. **[Node.js 24](https://nodejs.org/)** with `npm`.
3. **Tauri prerequisites** for your operating system:
   - **macOS:** Xcode Command Line Tools (`xcode-select --install`).
   - **Windows:** Visual Studio Build Tools with the **Desktop development with C++** workload and the WebView2 Runtime.
   - **Linux:** follow the [Tauri Linux prerequisites](https://v2.tauri.app/start/prerequisites/#linux) for your distribution.

## Setup

Clone the repository and install frontend dependencies:

```sh
git clone https://github.com/CoreInfraAI/wizard.git
cd wizard
npm ci --include=dev --prefix crates/wizard-gui/wizard-ui
```

## Running locally

Quit any running CoreInfra Wizard instance first—the application allows only one instance, including development builds. Local builds share saved account and proxy settings with an installed Wizard.

Run with Vite hot reload and Rust file watching (with updater checks disabled):

```sh
cargo x run
```

Or invoke the Tauri CLI directly:

```sh
node crates/wizard-gui/wizard-ui/node_modules/@tauri-apps/cli/tauri.js dev
```

To build and open a standalone ad-hoc signed debug `.app` on macOS without updater checks:

```sh
node crates/wizard-gui/wizard-ui/node_modules/@tauri-apps/cli/tauri.js build --debug --bundles app --config '{"plugins":{"updater":{"endpoints":[]}}}'
open "target/debug/bundle/macos/CoreInfra Wizard.app"
```

### UI preview and Storybook

Run the browser UI preview with local Tauri IPC mocks (`http://127.0.0.1:1422/preview.html`):

```sh
npm run dev:mock --prefix crates/wizard-gui/wizard-ui
```

Run or build the Storybook component catalog (`http://127.0.0.1:6006/`):

```sh
npm run storybook --prefix crates/wizard-gui/wizard-ui
npm run build-storybook --prefix crates/wizard-gui/wizard-ui
```

## Building release bundles

Choose a bundle format for your operating system:

- **macOS:** `app`, `dmg`
- **Windows:** `nsis`, `msi`
- **Linux:** `appimage`, `deb`, `rpm`

Run from the repository root, replacing `BUNDLE` with your chosen format:

```sh
node crates/wizard-gui/wizard-ui/node_modules/@tauri-apps/cli/tauri.js build --bundles BUNDLE
```

On macOS, a Finder window showing the mounted disk image may open while `.dmg` is being built—do not interact with it. If `.dmg` creation fails, build with `--bundles app` instead or allow your terminal to control Finder in **System Settings → Privacy & Security → Automation**.

Generated bundles are written under `target/release/bundle/`:

| Bundle | Path |
| --- | --- |
| `app` | `target/release/bundle/macos/CoreInfra Wizard.app` |
| `dmg` | `target/release/bundle/dmg/*.dmg` |
| `nsis` | `target/release/bundle/nsis/*.exe` |
| `msi` | `target/release/bundle/msi/*.msi` |
| `appimage` | `target/release/bundle/appimage/*.AppImage` |
| `deb` | `target/release/bundle/deb/*.deb` |
| `rpm` | `target/release/bundle/rpm/*.rpm` |

## Testing and checks

Run the workspace CI checks (frontend TypeScript check, Rust formatting, compilation, Clippy, and Rust tests):

```sh
cargo x ci
```

Run frontend tests and production build:

```sh
npm test --prefix crates/wizard-gui/wizard-ui
npm run build --prefix crates/wizard-gui/wizard-ui
```

Additional platform tests:

- Linux package and proxy lifecycle tests: `bash tests/linux-packages.sh`
- Native automatic updater test: see [`tests/updater-fixture/README.md`](tests/updater-fixture/README.md)

## Packaging and release signing

- [Linux packaging and release signing](crates/wizard-gui/linux/README.md#release-signing)
- [Windows packaging and release signing](crates/wizard-gui/windows/README.md#windows-release-signing)
