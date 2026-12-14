#!/usr/bin/env python3
"""Exercise the production updater with signed native bundles and an actual restart.

macOS uses a disposable .app. Linux/Windows install a separately identified fixture
on ephemeral CI runners. No production signing keys, Hub account or proxy service.
"""

import argparse
import hashlib
import http.server
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
FIXTURE = Path(__file__).resolve().parent
CLI = ROOT / "crates/wizard-gui/wizard-ui/node_modules/@tauri-apps/cli/tauri.js"
NAME = "wizard-updater-fixture"
PRODUCT = "Wizard Updater Fixture"


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def run(command, *, env=None, log=None, cwd=FIXTURE):
    # A raw Windows command line is needed for NSIS's nonstandard /D parser.
    arguments = command if isinstance(command, str) else [str(arg) for arg in command]
    result = subprocess.run(
        arguments, cwd=cwd, env=env, shell=False,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        encoding="utf-8", errors="replace", timeout=1800,
    )
    if log:
        log.write_text(result.stdout, encoding="utf-8")
    if result.returncode:
        # Signer output contains a private key; never include it in diagnostics.
        detail = "\n".join(result.stdout.splitlines()[-80:]) if log else ""
        program = command if isinstance(command, str) else command[0]
        raise RuntimeError(f"{program} failed ({result.returncode})\n{detail}")
    return result.stdout.strip()


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def events(report):
    if not report.exists():
        return []
    result = []
    for line in report.read_text(encoding="utf-8").splitlines():
        try:
            result.append(json.loads(line))
        except json.JSONDecodeError:
            pass  # The observer may currently be appending the last line.
    return result


def wait_for(report, predicate, description, timeout=120):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        current = events(report)
        if predicate(current):
            return current
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {description}: {events(report)[-12:]}")


class ReleaseServer(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), ReleaseHandler)
        self.payload = b""
        self.signature = ""
        self.valid = threading.Event()
        self.requests = []

    @property
    def origin(self):
        return f"http://127.0.0.1:{self.server_port}"


class ReleaseHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.requests.append(self.path)
        if self.path == "/latest.json":
            payload = json.dumps({
                "version": "2.0.0",
                "url": self.server.origin + "/bundle",
                "signature": self.server.signature,
                "notes": "Native automatic updater integration test",
            }).encode()
        elif self.path == "/bundle":
            payload = self.server.payload
            if not self.server.valid.is_set():
                # Preserve the signature but corrupt the actual signed package.
                payload = payload[:-1] + bytes([payload[-1] ^ 1])
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_):
        pass


def build(version, server, scratch, reports, key):
    bundle = {"darwin": "app", "linux": "deb", "win32": "nsis"}[sys.platform]
    config = scratch / f"config-{version}.json"
    config.write_text(json.dumps({
        "version": version,
        # Tauri also expands generate_context! in the GUI library dependency.
        # Give both crates the fixture assets, including on a clean CI checkout.
        "build": {"frontendDist": str(FIXTURE / "web")},
        "bundle": {"createUpdaterArtifacts": True},
        "plugins": {"updater": {
            "endpoints": [server.origin + "/latest.json"],
            "pubkey": key.with_suffix(".pub").read_text().strip(),
            "dangerousInsecureTransportProtocol": True,
        }},
    }), encoding="utf-8")
    env = dict(os.environ, TAURI_SIGNING_PRIVATE_KEY=str(key),
               TAURI_SIGNING_PRIVATE_KEY_PASSWORD="", CARGO_TARGET_DIR=str(ROOT / "target"))
    print(f"Building signed {bundle} fixture {version}", flush=True)
    run(["node", CLI, "build", "--debug", "--ci", "--bundles", bundle,
         "--config", config], env=env, log=reports / f"build-{version}.log")
    bundles = ROOT / "target/debug/bundle"
    pattern = {"darwin": "macos/*.app.tar.gz", "linux": f"deb/*_{version}_*.deb",
               "win32": f"nsis/*_{version}_*-setup.exe"}[sys.platform]
    candidates = [p for p in bundles.glob(pattern) if PRODUCT in p.name or NAME in p.name]
    require(len(candidates) == 1, f"Expected one native fixture artifact: {candidates}")
    artifact = candidates[0]
    saved = scratch / version / artifact.name
    saved.parent.mkdir()
    shutil.copy2(artifact, saved)
    signature = Path(str(artifact) + ".sig").read_text().strip()
    if sys.platform == "darwin":
        shutil.copytree(bundles / "macos" / f"{PRODUCT}.app", saved.parent / f"{PRODUCT}.app")
    return saved, signature


def install_old(artifact, scratch, reports):
    if sys.platform == "darwin":
        app = scratch / f"{PRODUCT}.app"
        shutil.copytree(artifact.parent / app.name, app)
        return app / "Contents/MacOS" / NAME
    if sys.platform == "linux":
        run(["sudo", "-n", "dpkg", "-i", artifact], log=reports / "install-old.log")
        return Path("/usr/bin") / NAME
    install = scratch / "installed fixture"
    # NSIS requires /D to be last and unquoted, even when its path has spaces.
    # Passing it as a list item lets Python quote the whole /D=... argument;
    # NSIS then ignores it and installs into its default directory instead.
    # Quote only the executable and ordinary arguments; no shell is involved.
    command = subprocess.list2cmdline([str(artifact), "/S"]) + f" /D={install}"
    print(f"Installing fixture into {install}", flush=True)
    run(command, log=reports / "install-old.log")
    return install / f"{NAME}.exe"


def cleanup(process, report):
    # Only PIDs reported by our isolated fixture or its directly launched process.
    pids = {item["pid"] for item in events(report) if item["event"] == "started"}
    if process and process.poll() is None:
        pids.add(process.pid)
    for pid in pids:
        try:
            if sys.platform == "win32":
                subprocess.run(["taskkill", "/F", "/PID", str(pid)], capture_output=True, timeout=10)
            else:
                os.kill(pid, signal.SIGTERM)
        except (ProcessLookupError, PermissionError):
            pass
    if process:
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
    if sys.platform == "linux":
        subprocess.run(["sudo", "-n", "dpkg", "--remove", NAME], capture_output=True, timeout=30)


def exercise(server, scratch, reports):
    key = scratch / "test-key"
    run(["node", CLI, "signer", "generate", "--ci", "-p", "", "-w", key])
    old, _ = build("1.0.0", server, scratch, reports, key)
    new, server.signature = build("2.0.0", server, scratch, reports, key)
    server.payload = new.read_bytes()
    executable = install_old(old, scratch, reports)
    require(executable.is_file(), f"Initial install did not create {executable}")
    before = digest(executable)
    report = reports / "events.jsonl"
    args = ["--updater-e2e-report", str(report), "--minimized", "argument with spaces — тест"]
    process = None
    try:
        print("Checking signature rejection before installation", flush=True)
        with (reports / "process.log").open("w", encoding="utf-8") as output:
            process = subprocess.Popen([str(executable), *args], stdout=output, stderr=output)
            rejected = wait_for(report, lambda items: any(
                item.get("state", {}).get("status") == "failed" for item in items
            ), "rejection of the tampered package")
            failure = next(item["state"]["message"] for item in rejected
                           if item.get("state", {}).get("status") == "failed")
            require("signature" in failure.lower() or "verify" in failure.lower(),
                    f"Expected a signature verification failure, got {failure}")
            starts = [item for item in rejected if item["event"] == "started"]
            require(len(starts) == 1 and starts[0]["version"] == "1.0.0", "Old fixture did not start")
            require(process.poll() is None, "Rejected package exited the old application")
            require(digest(executable) == before, "Rejected package modified the installed executable")
            require(not any(item.get("state", {}).get("status") == "installing" for item in rejected),
                    "Installation started before verification")

            print("Serving the valid package; waiting for automatic retry, install and restart", flush=True)
            server.valid.set()
            finished = wait_for(report, lambda items: any(
                item.get("version") == "2.0.0" and item.get("state", {}).get("status") == "up_to_date"
                for item in items
            ), "new version to restart and check itself", timeout=180)
            starts = [item for item in finished if item["event"] == "started"]
            require([item["version"] for item in starts] == ["1.0.0", "2.0.0"],
                    f"Expected exactly one automatic restart: {starts}")
            require(starts[0]["pid"] != starts[1]["pid"], "New process was not launched")
            require(Path(starts[1]["executable"]).resolve() == executable.resolve(),
                    "Restart launched a different installation")
            require(starts[1]["args"] == [arg for arg in args if arg != "--minimized"],
                    f"Restart lost arguments: {starts[1]['args']}")
            require(digest(executable) != before, "Installed executable was not replaced")
            require(not any(item.get("state", {}).get("status") in ("available", "ready_to_install")
                            for item in finished), "Updater required a manual approval stage")
            (reports / "result.json").write_text(json.dumps({
                "platform": sys.platform, "passed": True, "old_pid": starts[0]["pid"],
                "new_pid": starts[1]["pid"], "old_sha256": before,
                "new_sha256": digest(executable), "requests": server.requests,
            }, indent=2), encoding="utf-8")
            print("PASS: rejected tampering, retried automatically, installed 2.0.0 and relaunched it", flush=True)
    finally:
        cleanup(process, report)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reports", type=Path, default=ROOT / "target/updater-e2e-reports")
    args = parser.parse_args()
    require(sys.platform in ("darwin", "linux", "win32"), "Unsupported native updater platform")
    require(sys.platform == "darwin" or os.environ.get("GITHUB_ACTIONS") == "true",
            "Linux/Windows fixture installation is restricted to ephemeral GitHub runners")
    reports = args.reports.resolve()
    reports.mkdir(parents=True, exist_ok=True)
    for stale in ("events.jsonl", "result.json"):
        (reports / stale).unlink(missing_ok=True)
    with ReleaseServer() as server, tempfile.TemporaryDirectory(prefix="wizard updater ") as temporary:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(server, Path(temporary).resolve(), reports)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
