"""Revaer's own stylesheet styles every page, in both colour themes."""

from urllib.parse import urlsplit

import pytest
from playwright.sync_api import Page, Request, expect

from tests.pages.app_shell import AppShell

ROUTES = ("/", "/indexers", "/search", "/media", "/torrents", "/settings", "/logs", "/health")
PRIMARY = "rgb(144, 28, 187)"


@pytest.mark.parametrize(
    ("theme", "surface"),
    (("revaer-dark", "rgb(28, 13, 58)"), ("revaer-light", "rgb(247, 245, 251)")),
)
def test_pages_use_the_built_stylesheet(
    app: AppShell, page: Page, theme: str, surface: str
) -> None:
    loaded: list[tuple[str, str]] = []

    def record(request: Request) -> None:
        loaded.append((request.resource_type, urlsplit(request.url).path))

    page.on("request", record)
    app.goto("/")
    root = page.locator("html")
    if root.get_attribute("data-theme") != theme:
        page.get_by_role("button", name="Toggle Theme").click()
    for route in ROUTES:
        app.goto(route)
        expect(root).to_have_attribute("data-theme", theme)
        sidebar, topbar = page.locator("#layout-sidebar"), page.locator("#layout-topbar")
        expect(sidebar).to_have_css("background-color", surface)
        expect(topbar).to_have_css("background-color", surface)
        # daisyUI's button and Tailwind's flex utility come only from the build.
        expect(page.locator("#layout-topbar .btn").first).to_have_css("display", "flex")
        expect(topbar).to_have_css("justify-content", "space-between")
        sidebar_box, topbar_box = sidebar.bounding_box(), topbar.bounding_box()
        assert sidebar_box is not None and topbar_box is not None
        assert sidebar_box["width"] == 256
        assert abs(topbar_box["x"] - (sidebar_box["x"] + sidebar_box["width"])) <= 1
    app.goto("/search")
    expect(page.locator(".btn-primary").first).to_have_css("background-color", PRIMARY)
    styles = [path for kind, path in loaded if kind == "stylesheet"]
    assert any(path.startswith("/tailwind-") for path in styles)
    assert not [
        path
        for kind, path in loaded
        if kind in ("stylesheet", "script") and path.startswith("/static/nexus/")
    ]
