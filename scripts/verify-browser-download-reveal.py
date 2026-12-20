"""Exercise a browser's real download and Show in folder command in a disposable profile."""

import argparse
from contextlib import suppress
import hashlib
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
from threading import Thread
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


def run(args):
    root = args.output.resolve()
    root.mkdir()
    downloads = root / "下載 Fixture"
    downloads.mkdir()
    path = downloads / FILENAME
    capture = root / "selection.txt"

    source = root / "receiver.rs"
    source.write_text(RECEIVER, encoding="utf-8")
    subprocess.run(["rustc", str(source), "-o", str(root / "SuperExplorer.exe")], check=True)
    helper = root / "superexplorer-shell-reveal.exe"
    shutil.copyfile(args.reveal, helper)
    environment = dict(os.environ, REVEAL_FIXTURE_CAPTURE=str(capture), LOCALAPPDATA=str(root))

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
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
                            button.click()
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
                        selection = capture.read_text(encoding="utf-8").splitlines()
                        if selection != ["/select,", str(path)]:
                            raise RuntimeError(f"Unexpected Shell selection: {selection!r}")
                        with helper.open("rb") as executable:
                            helper_hash = hashlib.file_digest(executable, "sha256").hexdigest()
                        return {
                            "browser": args.browser,
                            "browserVersion": browser.capabilities["browserVersion"],
                            "headless": True,
                            "control": control,
                            "selection": selection,
                            "residentSha256": helper_hash,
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
    args = parser.parse_args()
    try:
        result = run(args)
        (args.output / "results.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    except Exception:
        if args.output.is_dir():
            (args.output / "failure.txt").write_text(traceback.format_exc(), encoding="utf-8")
        raise


if __name__ == "__main__":
    main()
