# CoreInfra Wizard

CoreInfra Wizard is a desktop application for connecting your AI agents to [CoreInfra AI Hub](https://hub.coreinfra.ai).

## Features

- Sign in to your CoreInfra AI Hub account and manage agent API tokens automatically.
- Detect, install, and configure supported agents: **Claude Desktop**, **Claude Code**, **ChatGPT / Codex**, **OpenCode**, and **Pi**.
- Optionally enable a local system proxy that routes OpenAI and Anthropic traffic through CoreInfra AI Hub while leaving all other traffic direct.
- Enable CoreInfra media tools (video, image, speech, and transcription) in supported agents.
- Receive automatic signed updates for Wizard and supported desktop applications.

## Download

Prebuilt installers and packages for **macOS** (Apple Silicon and Intel), **Windows** (x64 and ARM64), and **Linux** (x64 DEB and RPM) are available on [GitHub Releases](https://github.com/CoreInfraAI/wizard/releases).

For Linux installation and package signature verification (Ubuntu, Debian, Fedora, and CentOS Stream), see the [Linux packages guide](crates/wizard-gui/linux/README.md).

## Development

For instructions on building from source, local development, testing, and release packaging, see [DEVELOPMENT.md](DEVELOPMENT.md).

## License

Except where separately noted, CoreInfra Wizard's original source code (including all versions released before the license file was added) is licensed under the [Mozilla Public License 2.0](LICENSE).

The Catalyst UI components and their derivatives in [`crates/wizard-gui/wizard-ui/src/components/catalyst/`](crates/wizard-gui/wizard-ui/src/components/catalyst/) are governed by the [Tailwind Plus commercial license](crates/wizard-gui/wizard-ui/src/components/catalyst/LICENSE.md) and are excluded from the MPL-2.0 grant, including when bundled in the application. Other third-party materials retain their respective licenses.
