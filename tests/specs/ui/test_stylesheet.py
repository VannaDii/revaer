"""Revaer's own stylesheet styles every page, in both colour themes."""

import re
from urllib.parse import urlsplit

import pytest
from playwright.sync_api import Page, Request, expect

from tests.pages.app_shell import AppShell

ROUTES = ("/", "/indexers", "/search", "/media", "/torrents", "/settings", "/logs", "/health")
PRIMARY = "rgb(144, 28, 187)"
READABLE = 4.5  # The WCAG AA contrast for text of normal size.


def luminance(colour: str) -> float:
    parsed = re.fullmatch(r"rgb\((\d+), (\d+), (\d+)\)", colour)
    assert parsed is not None, f"expected a solid colour, got {colour}"
    red, green, blue = (
        value / 12.92 if value <= 0.04045 else ((value + 0.055) / 1.055) ** 2.4
        for value in (int(part) / 255 for part in parsed.groups())
    )
    return 0.2126 * red + 0.7152 * green + 0.0722 * blue


def contrast(first: str, second: str) -> float:
    darker, lighter = sorted((luminance(first), luminance(second)))
    return (lighter + 0.05) / (darker + 0.05)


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


@pytest.mark.parametrize("theme", ("revaer-dark", "revaer-light"))
def test_text_on_message_boxes_is_readable(app: AppShell, page: Page, theme: str) -> None:
    app.goto("/")
    root = page.locator("html")
    if root.get_attribute("data-theme") != theme:
        page.get_by_role("button", name="Toggle Theme").click()
    expect(root).to_have_attribute("data-theme", theme)
    page.locator("#layout-content").evaluate(
        """content => {
            for (const kind of ["info", "success", "warning", "error"]) {
                const box = document.createElement("div");
                box.className = `alert alert-${kind}`;
                box.dataset.testid = "message-box";
                const close = document.createElement("button");
                close.className = "btn btn-ghost btn-xs";
                box.append(Object.assign(document.createElement("span"), {textContent: kind}));
                box.append(close);
                content.append(box);
            }
        }"""
    )
    boxes = page.get_by_test_id("message-box")
    expect(boxes).to_have_count(4)
    unreadable = {}
    for box in boxes.all():
        background = box.evaluate("box => getComputedStyle(box).backgroundColor")
        for part in ("span", "button"):
            colour = box.locator(part).evaluate("part => getComputedStyle(part).color")
            if (value := contrast(colour, background)) < READABLE:
                unreadable[f"{part} on {box.inner_text()}"] = round(value, 2)
    assert unreadable == {}
