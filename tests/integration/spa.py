"""Optional same-Hub browser observation. No API mocks, cookies or screenshots on disk."""
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
from threading import Timer
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright


@contextmanager
def preview(cfg):
    # The built SPA is served by Vite with its existing same-origin Hub proxy.
    web = Path(__file__).resolve().parents[2] / "apps/web"
    env = dict(os.environ, AW_HUB_ORIGIN=f"http://127.0.0.1:{cfg['port']}")
    port = str(urlsplit(cfg["origin"]).port)
    proc = subprocess.Popen(
        ["node", "node_modules/vite/bin/vite.js", "preview", "--host", "127.0.0.1",
         "--port", port, "--strictPort"],
        cwd=web, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True
    )
    startup = Timer(30, proc.terminate)
    startup.start()
    try:
        for line in proc.stdout:
            if cfg["origin"] in line:
                startup.cancel()
                yield
                return
        raise RuntimeError("Vite preview did not start")
    finally:
        startup.cancel()
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def inspect_spa(cfg, email, password, workspace, task):
    origin = cfg["origin"]
    base = "/v1/workspaces/" + workspace
    detail = base + "/tasks/" + task
    responses = {}

    def record(response):
        responses[urlsplit(response.url).path] = response.status

    with preview(cfg), sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=cfg["chromium"], headless=True)
        try:
            page = browser.new_page(viewport={"width": 1440, "height": 960})
            page.set_default_timeout(10000)
            page.route("**/*", lambda r: r.continue_() if r.request.url.startswith(origin + "/")
                       else r.abort())
            page.on("response", record)
            page.goto(origin + "/account/sign-in")
            page.get_by_label("Email").fill(email)
            page.get_by_label("Password").fill(password)
            page.get_by_role("button", name="Sign in").click()
            page.wait_for_url(origin + "/")
            page.locator('select[aria-label="Workspace"]').select_option(value=workspace)
            page.wait_for_load_state("networkidle")
            page.goto(origin + "/tasks", wait_until="networkidle")
            page.goto(origin + "/tasks/" + task, wait_until="networkidle")
            for path in ["/v1/auth/login", "/v1/auth/session", "/v1/workspaces", detail, detail + "/context"]:
                if responses.get(path) != 200:
                    raise RuntimeError("SPA sign-in or authorized read unavailable")
            if not page.get_by_role("heading", name="Integration sample").is_visible():
                raise RuntimeError("SPA did not display the task title")
            print(f"Chromium {browser.version}: sign-in, workspace, task title and context GET observed")
            for label, path in [("task list", base + "/tasks"), ("task reviews", detail + "/reviews")]:
                status = responses.get(path)
                if status == 405:
                    print(f"SPA {label}: BLOCKED (GET 405); no full SPA workflow claim")
                elif status != 200:
                    raise RuntimeError(f"SPA {label}: unexpected response")
        finally:
            browser.close()
