"""Exercise a browser's real download and Show in folder command in a disposable profile."""

import argparse
from contextlib import ExitStack, suppress
import ctypes
import hashlib
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
from threading import Thread
from time import monotonic
import traceback
from urllib.parse import quote

from selenium import webdriver
from selenium.webdriver.chrome.service import Service as ChromeService
from selenium.webdriver.common.by import By
from selenium.common.exceptions import WebDriverException
from selenium.webdriver.firefox.service import Service as FirefoxService
from selenium.webdriver.support.ui import WebDriverWait


FILENAME = "下載 β.txt"
PAYLOAD = b"Local SuperExplorer browser reveal fixture\n"

RECEIVER = r'''
#![windows_subsystem = "windows"]
fn main() {
    let result = std::path::PathBuf::from(std::env::var_os("REVEAL_FIXTURE_CAPTURE").unwrap());
    let pending = result.with_extension("pending");
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    std::fs::write(&pending, args.join("\n")).unwrap();
    std::fs::rename(pending, result).unwrap();
}
'''

CHROME_REVEAL = """
const root = document.querySelector('downloads-manager')?.shadowRoot;
const item = [...(root?.querySelectorAll('downloads-item') || [])]
    .find(row => row.data?.fileName === arguments[0]);
const button = item?.shadowRoot.querySelector('#quick-show-in-folder, #show');
if (!button || button.hidden || button.disabled) return null;
return button;
"""

FIREFOX_REVEAL = """
const row = [...document.querySelectorAll('richlistitem')]
    .find(item => item.getAttribute('displayName') === arguments[0]
        || item.querySelector('.downloadTarget')?.getAttribute('value') === arguments[0]);
const button = row?.querySelector('.downloadButton');
if (!button || button.hidden || button.disabled) return null;
return button;
"""


class Page(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/payload":
            body = PAYLOAD
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header(
                "Content-Disposition", "attachment; filename*=UTF-8''" + quote(FILENAME)
            )
        elif self.path == "/":
            body = b'<!doctype html><a id="download" href="/payload">Download fixture</a>'
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
        else:
            self.send_error(404)
            return
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def open_browser(args, root, downloads):
    if args.browser == "chrome":
        options = webdriver.ChromeOptions()
        options.binary_location = str(args.executable)
        options.add_argument(f"--user-data-dir={root / 'chrome-profile'}")
        options.add_argument("--no-first-run")
        options.add_argument("--disable-background-networking")
        options.add_argument("--headless=new")
        options.add_experimental_option(
            "prefs",
            {"download.default_directory": str(downloads), "download.prompt_for_download": False},
        )
        service = ChromeService(str(args.driver), log_output=str(root / "driver.log"))
        return webdriver.Chrome(service=service, options=options)

    options = webdriver.FirefoxOptions()
    options.binary_location = str(args.executable)
    options.set_preference("browser.download.folderList", 2)
    options.set_preference("browser.download.dir", str(downloads))
    options.set_preference("browser.helperApps.neverAsk.saveToDisk", "text/plain")
    options.set_preference("browser.download.alwaysOpenPanel", False)
    options.add_argument("-headless")
    service = FirefoxService(
        str(args.driver),
        service_args=["--allow-system-access"],
        log_output=str(root / "driver.log"),
    )
    return webdriver.Firefox(service=service, options=options)


def close_fixture(process, window=None):
    if process.poll() is not None:
        return
    if window:
        owner = ctypes.c_ulong()
        ctypes.windll.user32.GetWindowThreadProcessId(ctypes.c_void_p(window), ctypes.byref(owner))
        if owner.value == process.pid:
            ctypes.windll.user32.PostMessageW(ctypes.c_void_p(window), 0x0010, 0, 0)
            with suppress(subprocess.TimeoutExpired):
                process.wait(timeout=5)
                return
    process.terminate()
    process.wait(timeout=5)


def start_window(executable, root, folder, background_tab=None, shared_state=None):
    profile = root / "profile"
    profile.mkdir(parents=True)
    extension_state = shared_state if shared_state is not None else root / "extension-state"
    extension_state.mkdir(exist_ok=True)
    env = dict(
        os.environ,
        LOCALAPPDATA=str(profile),
        APPDATA=str(profile),
        EXPLORER_INITIAL_PATH=str(folder),
        EXPLORER_LOG_DIR=str(root / "logs"),
        EXPLORER_AUTO_CLOSE_MS="85000",
        EXPLORER_UITEST_EXTENSION_STATE_ROOT=str(extension_state),
        SUPEREXPLORER_BACKGROUND="1",
        SUPEREXPLORER_DISABLE_REPEATED_LAUNCH_DETECTION="1",
    )
    if background_tab is not None:
        env["SUPEREXPLORER_INITIAL_TABS"] = json.dumps({
            "tabs": [
                {"location": {"FileSystem": str(path)}, "display_title": path.name}
                for path in (background_tab, folder)
            ],
            "active": 1,
        })
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = 4  # SW_SHOWNOACTIVATE
    with (root / "console.log").open("wb") as console:
        return subprocess.Popen(
            [executable], env=env, startupinfo=startup, stdout=console, stderr=subprocess.STDOUT
        )


def inspect_windows(
    target=None, other=None, *, require_selection=False, background_tab=False,
    executable=None, before_launch=False,
):
    script = Path(__file__).with_name("verify-browser-download-reveal-windows.ps1")
    cmd = ["pwsh", "-NoProfile", "-File", str(script), "-FileName", FILENAME]
    if executable is None:
        cmd += ["-TargetProcessId", str(target.pid), "-OtherProcessId", str(other.pid)]
    else:
        cmd += ["-FixtureExecutable", str(executable)]
        if before_launch:
            cmd.append("-BeforeLaunch")
    if require_selection:
        cmd.append("-RequireSelection")
    if background_tab:
        cmd.append("-BackgroundTab")
    result = subprocess.run(cmd, capture_output=True, encoding="utf-8", timeout=28)
    if result.returncode != 0:
        raise RuntimeError(result.stderr.strip() or result.stdout.strip())
    return json.loads(result.stdout)


def restore_foreground(original, windows):
    user = ctypes.windll.user32
    current = user.GetForegroundWindow()
    if original and current and current in windows:
        user.SetForegroundWindow(ctypes.c_void_p(original))


def run(args):
    root = args.output.resolve()
    root.mkdir()
    downloads = root / "下載 Fixture"
    downloads.mkdir()
    path = downloads / FILENAME
    capture = root / "selection.txt"

    explorer = root / "SuperExplorer.exe"
    if args.explorer:
        if b"EXPLORER_UITEST_EXTENSION_STATE_ROOT" not in args.explorer.read_bytes():
            raise ValueError("Build SuperExplorer with --features uitest-support for the warm fixture")
        shutil.copyfile(args.explorer, explorer)
    else:
        source = root / "receiver.rs"
        source.write_text(RECEIVER, encoding="utf-8")
        subprocess.run(["rustc", str(source), "-o", str(explorer)], check=True)
    helper = root / "superexplorer-shell-reveal.exe"
    shutil.copyfile(args.reveal, helper)
    fallback_log = root / "fallback-logs"
    environment = dict(
        os.environ, REVEAL_FIXTURE_CAPTURE=str(capture), LOCALAPPDATA=str(root), APPDATA=str(root),
        EXPLORER_LOG_DIR=str(fallback_log), EXPLORER_AUTO_CLOSE_MS="10000",
        SUPEREXPLORER_DISABLE_REPEATED_LAUNCH_DETECTION="1",
    )
    if args.explorer:
        fallback_extension_state = root / "fallback-extension-state"
        fallback_extension_state.mkdir()
        environment["EXPLORER_UITEST_EXTENSION_STATE_ROOT"] = str(fallback_extension_state)
    if args.cold_window:
        environment["SUPEREXPLORER_BACKGROUND"] = "1"
        environment["EXPLORER_AUTO_CLOSE_MS"] = "20000"

    with ExitStack() as cleanup, ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        target = other = initial = None
        hwnds = {}
        shared_state = root / "shared-extension-state" if args.shared_extension_state else None
        if args.explorer:
            ctypes.windll.user32.GetForegroundWindow.restype = ctypes.c_void_p
            original_foreground = ctypes.windll.user32.GetForegroundWindow()
            (downloads / "target-window.txt").write_text("target", encoding="utf-8")
            if args.cold_window:
                cleanup.callback(lambda: restore_foreground(original_foreground, (hwnds.get("targetWindow"),)))
        if args.explorer and not args.cold_window:
            decoy = root / "其他 Fixture"
            decoy.mkdir()
            (decoy / "other-window.txt").write_text("decoy", encoding="utf-8")
            (decoy / FILENAME).write_text("same name in another directory", encoding="utf-8")
            if args.background_tab:
                foreground_folder = root / "active Fixture"
                foreground_folder.mkdir()
                (foreground_folder / "active-window.txt").write_text("active tab", encoding="utf-8")
                target = start_window(explorer, root / "target-window", foreground_folder, downloads, shared_state)
            else:
                target = start_window(explorer, root / "target-window", downloads, shared_state=shared_state)
            cleanup.callback(lambda: close_fixture(target, hwnds.get("targetWindow")))
            other = start_window(explorer, root / "other-window", decoy, shared_state=shared_state)
            cleanup.callback(lambda: close_fixture(other, hwnds.get("otherWindow")))
            cleanup.callback(
                lambda: restore_foreground(original_foreground, (hwnds.get("targetWindow"), hwnds.get("otherWindow")))
            )
            initial = inspect_windows(target, other, background_tab=args.background_tab)
            hwnds.update(initial)
            state_roots = [shared_state] if shared_state else [
                root / window / "extension-state" for window in ("target-window", "other-window")
            ]
            for state_root in state_roots:
                probe = state_root / "safe-mode-probe-v1.json"
                if not probe.is_file():
                    raise RuntimeError(f"Missing isolated extension state probe in {state_root}")
            if shared_state:
                leases = list(shared_state.glob("state/native-call-markers-v1/*/owner.lease"))
                if len(leases) != 2:
                    raise RuntimeError(f"Expected two launches in the shared extension state, found {len(leases)}")
                for window in ("target-window", "other-window"):
                    log = root / window / "logs" / "explorer.log"
                    if 'event="extension_safe_mode_offer_ready"' in log.read_text(encoding="utf-8"):
                        raise RuntimeError(f"{window} entered Safe Mode with fresh shared extension state")
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            with subprocess.Popen([helper, downloads], stdin=subprocess.PIPE, env=environment) as resident:
                try:
                    with open_browser(args, root, downloads) as browser:
                        wait = WebDriverWait(browser, 12, poll_frequency=0.1)
                        browser.get(f"http://127.0.0.1:{server.server_port}/")
                        browser.find_element(By.ID, "download").click()
                        wait.until(
                            lambda _: path.is_file() and path.read_bytes() == PAYLOAD,
                            "Download did not complete",
                        )
                        if resident.poll() is not None:
                            raise RuntimeError(f"Shell reveal resident exited with code {resident.returncode}")
                        try:
                            if args.browser == "chrome":
                                browser.get("chrome://downloads/")
                                command = CHROME_REVEAL
                            else:
                                original_tabs = browser.window_handles
                                with browser.context(browser.CONTEXT_CHROME):
                                    browser.execute_script(
                                        "window.openTrustedLinkIn('about:downloads', 'tab');"
                                    )
                                new_tab = wait.until(
                                    lambda driver: next(
                                        (handle for handle in driver.window_handles if handle not in original_tabs),
                                        None,
                                    )
                                )
                                browser.switch_to.window(new_tab)
                                command = FIREFOX_REVEAL
                            button = wait.until(
                                lambda driver: driver.execute_script(command, FILENAME),
                                "Show in folder control unavailable",
                            )
                            control = (
                                button.get_attribute("aria-label")
                                or button.get_attribute("tooltiptext")
                                or button.get_attribute("id")
                            )
                            if args.cold_window:
                                inspect_windows(executable=explorer, before_launch=True)
                            clicked = monotonic()
                            button.click()
                            if not args.explorer:
                                wait.until(
                                    lambda _: capture.is_file(),
                                    "The browser did not send a Shell selection to the resident",
                                )
                        except Exception:
                            with suppress(WebDriverException):
                                (root / "downloads-page.html").write_text(
                                    browser.page_source, encoding="utf-8"
                                )
                            raise
                        if args.cold_window:
                            selection = inspect_windows(executable=explorer)
                            hwnds.update(selection)
                            mode = "cold-window"
                        elif target is not None:
                            selection = inspect_windows(
                                target, other, require_selection=True, background_tab=args.background_tab
                            )
                            if any(fallback_log.glob("*.log")):
                                raise RuntimeError("Shell reveal launched a fallback SuperExplorer process")
                            if any(selection[key] != initial[key] for key in ("targetWindow", "otherWindow")):
                                raise RuntimeError("Shell reveal replaced an existing window")
                            mode = "background-tab" if args.background_tab else "warm"
                        else:
                            selection = capture.read_text(encoding="utf-8").splitlines()
                            if selection != ["/select,", str(path)]:
                                raise RuntimeError(f"Unexpected Shell selection: {selection!r}")
                            mode = "cold"
                        action_to_verified_ms = round((monotonic() - clicked) * 1000)
                        with helper.open("rb") as executable:
                            helper_hash = hashlib.file_digest(executable, "sha256").hexdigest()
                        with explorer.open("rb") as executable:
                            explorer_hash = hashlib.file_digest(executable, "sha256").hexdigest()
                        return {
                            "browser": args.browser,
                            "browserVersion": browser.capabilities["browserVersion"],
                            "headless": True,
                            "mode": mode,
                            "sharedExtensionState": args.shared_extension_state,
                            "control": control,
                            "selection": selection,
                            "actionToVerifiedMs": action_to_verified_ms,
                            "residentSha256": helper_hash,
                            "receiverSha256": explorer_hash,
                        }
                finally:
                    resident.stdin.close()
                    try:
                        resident.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        resident.terminate()
                        raise
        finally:
            server.shutdown()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("browser", choices=("chrome", "firefox"))
    for name in ("executable", "driver", "reveal", "output"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--explorer", type=Path, help="Use a real SuperExplorer built with uitest-support")
    parser.add_argument("--cold-window", action="store_true", help="Start and verify a real Explorer window from the browser request")
    parser.add_argument("--background-tab", action="store_true", help="Start with the download folder in an inactive tab")
    parser.add_argument("--shared-extension-state", action="store_true", help="Start both windows with the same isolated extension state")
    args = parser.parse_args()
    if args.cold_window and (not args.explorer or args.background_tab or args.shared_extension_state):
        parser.error("--cold-window requires --explorer and cannot be combined with warm-window options")
    if args.background_tab and not args.explorer:
        parser.error("--background-tab requires --explorer")
    if args.shared_extension_state and not args.explorer:
        parser.error("--shared-extension-state requires --explorer")
    try:
        result = run(args)
        (args.output / "results.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    except Exception:
        if args.output.is_dir():
            (args.output / "failure.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


if __name__ == "__main__":
    main()
