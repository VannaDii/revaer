"""Overview routes, sidebar navigation and icon-only topbar controls."""

import re
from itertools import pairwise

import pytest
from playwright.sync_api import Page, expect

from tests.pages.app_shell import AppShell
from tests.pages.overview import expect_dashboard, expect_health
from tests.pages.settings import SettingsPage
from tests.pages.torrents import TorrentsPage


def test_dashboard(app: AppShell, page: Page) -> None:
    app.goto("/")
    expect_dashboard(page)


def test_health(app: AppShell, page: Page) -> None:
    app.goto("/health")
    expect_health(page)


def test_sidebar_routes(app: AppShell, page: Page) -> None:
    app.goto("/")
    expect_dashboard(page)
    app.navigate("Torrents")
    expect(page).to_have_url(re.compile(r"/torrents$"))
    TorrentsPage(page).expect_loaded()
    app.navigate("Settings")
    expect(page).to_have_url(re.compile(r"/settings$"))
    SettingsPage(page).expect_loaded()


def test_icon_controls(app: AppShell, page: Page) -> None:
    app.goto("/")
    expect(page.get_by_test_id("server-menu-icon").locator("svg rect")).to_have_count(3)
    locale = page.locator('[aria-label="Locale"]')
    expect(locale.locator("img")).to_have_attribute("src", re.compile(r"/gb\.svg$"))
    expect(locale.locator("img")).to_have_class(re.compile("rounded-full"))
    locale.click()
    menu = page.locator(".locale-menu__content")
    expect(menu).to_be_visible()
    expect(menu.locator("img").first).to_have_class(re.compile("rounded-full"))
    expect(menu.locator('img[src*="/gb.svg"]')).to_have_count(1)
    indicator = page.locator("#layout-sidebar .sse-indicator")
    expect(indicator).to_have_attribute("aria-label", re.compile(".+"))
    expect(indicator).to_have_class(re.compile("btn-circle"))
    expect(indicator).to_have_class(re.compile("btn-sm"))
    expect(page.locator("#layout-sidebar .sse-indicator__label")).to_have_count(0)
    logout = page.get_by_role("button", name="Logout")
    expect(logout).to_be_visible()
    expect(logout).to_have_attribute("data-tip", "Logout")
    expect(logout).not_to_have_text(re.compile("Logout"))
    sidebar_box = page.locator("#layout-sidebar").bounding_box()
    logout_box, indicator_box = logout.bounding_box(), indicator.bounding_box()
    assert sidebar_box is not None and logout_box is not None and indicator_box is not None
    assert logout_box["x"] + logout_box["width"] <= sidebar_box["x"] + sidebar_box["width"] + 1
    assert abs(logout_box["width"] - indicator_box["width"]) <= 1
    assert abs(logout_box["height"] - indicator_box["height"]) <= 1


def test_settings_tabs(app: AppShell, page: Page) -> None:
    app.goto("/settings")
    settings = SettingsPage(page)
    settings.expect_loaded()
    for label in ("Downloads", "Seeding", "Network", "Storage", "Labels", "System"):
        settings.select_tab(label)


def test_hover_sidebar_opens_above_the_top_bar(app: AppShell, page: Page) -> None:
    app.goto("/")
    sidebar = page.locator("#layout-sidebar")
    pin = page.get_by_title("Toggle sidebar hover")
    pin.click()
    page.mouse.move(800, 400)
    expect(sidebar).not_to_be_in_viewport()
    page.mouse.move(1, 400)
    expect(sidebar).to_be_in_viewport(ratio=1)
    # The pin button is level with the top bar. This click needs it on top.
    pin.click()
    page.mouse.move(800, 400)
    expect(sidebar).to_be_in_viewport(ratio=1)
    expect(page.locator("#layout-sidebar-hover-trigger")).not_to_be_checked()
    sidebar_box = sidebar.bounding_box()
    topbar_box = page.locator("#layout-topbar").bounding_box()
    assert sidebar_box is not None and topbar_box is not None
    assert abs(topbar_box["x"] - sidebar_box["width"]) <= 1


def test_sign_in_prompt_covers_the_open_drawer(app: AppShell, page: Page) -> None:
    # Logging out deletes the API key, which the other scenarios share.
    page.route(
        "**/v1/config",
        lambda route: (
            route.fulfill(json={}) if route.request.method == "PATCH" else route.continue_()
        ),
    )
    page.set_viewport_size({"width": 390, "height": 844})
    app.goto("/")
    sidebar = page.locator("#layout-sidebar")
    page.locator('#layout-topbar label[for="layout-sidebar-toggle-trigger"]').click()
    expect(sidebar).to_be_in_viewport(ratio=1)
    page.get_by_role("button", name="Logout").click()
    prompt = page.locator(".auth-overlay")
    expect(prompt).to_be_visible()
    for button in prompt.get_by_role("button").all():
        expect(button).to_be_in_viewport(ratio=1)
    # Both clicks need the prompt above the drawer and its backdrop.
    prompt.get_by_role("tab").first.click()
    prompt.get_by_role("button", name="Dismiss").last.click()
    expect(prompt).to_be_hidden()
    expect(sidebar).to_be_in_viewport(ratio=1)


@pytest.mark.parametrize(
    ("theme", "highlight"),
    (("revaer-dark", "rgb(20, 8, 46)"), ("revaer-light", "rgb(236, 232, 245)")),
)
def test_sidebar_menu_marks_the_current_page(
    app: AppShell, page: Page, theme: str, highlight: str
) -> None:
    plain = "rgba(0, 0, 0, 0)"
    routes = ("/", "/indexers", "/search", "/media", "/torrents", "/settings")
    items = page.locator("#layout-sidebar .menu-item")

    def expect_marked(route: str) -> None:
        expect(items).to_have_count(len(routes))
        for index, path in enumerate(routes):
            item = items.nth(index)
            expect(item).to_have_attribute("href", path)
            expect(item).to_have_css("background-color", highlight if path == route else plain)
            expect(item).to_have_css("font-weight", "500" if path == route else "400")

    app.goto("/")
    root = page.locator("html")
    if root.get_attribute("data-theme") != theme:
        page.get_by_role("button", name="Toggle Theme").click()
    for route in routes:
        app.goto(route)
        expect(root).to_have_attribute("data-theme", theme)
        heading = page.locator("#layout-sidebar .menu-label")
        expect(heading).to_have_css("font-size", "14px")
        expect(heading).to_have_css("font-weight", "500")
        page.mouse.move(800, 400)
        expect_marked(route)
        for item in items.all():
            row, icon = item.bounding_box(), item.locator("svg").bounding_box()
            name = item.locator(".sidebar-nav__label").bounding_box()
            assert row is not None and icon is not None and name is not None
            assert abs(row["height"] - 32) <= 1
            assert abs(icon["y"] + icon["height"] / 2 - (name["y"] + name["height"] / 2)) <= 1
            assert row["x"] + 9 <= icon["x"] < icon["x"] + icon["width"] < name["x"]
    # The last page is Settings, so the first item is plain until it is hovered.
    items.first.hover()
    expect(items.first).to_have_css("background-color", highlight)
    page.mouse.move(800, 400)
    expect_marked("/settings")

    page.set_viewport_size({"width": 390, "height": 844})
    page.locator('#layout-topbar label[for="layout-sidebar-toggle-trigger"]').click()
    expect(page.locator("#layout-sidebar")).to_be_in_viewport(ratio=1)
    expect_marked("/settings")
    rows = [item.bounding_box() for item in items.all()]
    tops = [row["y"] for row in rows if row is not None]
    assert len(tops) == len(routes)
    assert all(abs(lower - upper - 34) <= 1 for upper, lower in pairwise(tops))
