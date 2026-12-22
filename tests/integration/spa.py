"""Optional same-Hub browser observation. No API mocks, cookies or screenshots on disk."""
from contextlib import contextmanager
import os
from pathlib import Path
import re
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
            # Vite applies terminal colors within the URL, including to the port.
            line = re.sub(r"\x1b\[[0-9;]*m", "", line)
            if line.split()[-2:] == ["Local:", f"{cfg['origin']}/"]:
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


def inspect_spa(cfg, email, password, workspace, task, review):
    origin = cfg["origin"]
    base = "/v1/workspaces/" + workspace
    detail = base + "/tasks/" + task
    responses = {}

    reads = {base + "/tasks": [], detail + "/reviews": []}

    def record(response):
        path = urlsplit(response.url).path
        responses[path] = response.status
        if path in reads:
            reads[path].append(response)

    def assert_read(path, field, expected):
        if not reads[path] or any(r.request.method != "GET" or r.status != 200 for r in reads[path]):
            raise RuntimeError("Expected successful SPA collection GET")
        items = reads[path][-1].json()["items"]
        if [item[field] for item in items] != [expected]:
            raise RuntimeError("SPA collection did not return the seeded row")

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
            assert_read(base + "/tasks", "task_id", task)
            link = page.get_by_role("link", name="Integration sample", exact=True)
            if not link.is_visible() or link.get_attribute("href") != "/tasks/" + task:
                raise RuntimeError("SPA did not render the seeded task link")
            focused = page.locator(":focus")
            graph_focused = page.get_by_role("link", name="Graph view", exact=True).and_(focused)
            task_focused = link.and_(focused)
            # Traverse the workspace shell without assigning focus programmatically.
            for _ in range(24):
                page.keyboard.press("Tab")
                if graph_focused.count() == 1:
                    break
            else:
                raise RuntimeError("Tab did not reach the task list's Graph view link")

            page.keyboard.press("Tab")
            if task_focused.count() != 1:
                raise RuntimeError("Tab did not move from Graph view to the seeded task link")
            page.keyboard.press("Shift+Tab")
            if graph_focused.count() != 1:
                raise RuntimeError("Shift+Tab did not move from the seeded task link to Graph view")
            page.keyboard.press("Tab")
            if task_focused.count() != 1:
                raise RuntimeError("Tab did not return to the seeded task link")

            # Client-side navigation does not reset the previous document's load state.
            with page.expect_response(lambda r: urlsplit(r.url).path == detail + "/context"), \
                    page.expect_response(lambda r: urlsplit(r.url).path == detail + "/reviews"):
                page.keyboard.press("Enter")
            page.wait_for_url(origin + "/tasks/" + task)
            assert_read(detail + "/reviews", "review_id", review)
            row = page.locator("li").filter(has=page.get_by_test_id("review-validity-label"))
            row.wait_for(state="visible")
            if row.count() != 1 or not row.is_visible() or row.inner_text().strip() != "requested Current":
                raise RuntimeError("SPA did not render the seeded current review")
            for path in ["/v1/auth/login", "/v1/auth/session", "/v1/workspaces", detail, detail + "/context"]:
                if responses.get(path) != 200:
                    raise RuntimeError("SPA sign-in or authorized read unavailable")
            if not page.get_by_role("heading", name="Integration sample").is_visible():
                raise RuntimeError("SPA did not display the task title")
            print(f"Chromium {browser.version}: sign-in, workspace, task title and context GET observed")
            print("SPA task list: GET 200, Integration sample link rendered: PASS")
            print("SPA task reviews: GET 200, requested Current rendered: PASS")
            print("SPA task list keyboard smoke: Tab, Shift+Tab and Enter: PASS")
        finally:
            browser.close()
