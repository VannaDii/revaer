"""Torrent controls, modal behavior and native pointer hit-testing for menus."""

import re
import uuid

import pytest
from playwright.sync_api import Page, expect

from tests.pages.app_shell import AppShell
from tests.pages.torrents import SAMPLE_NAME, TorrentsPage
from tests.support.polling import eventually


def test_list_controls(app: AppShell, page: Page) -> None:
    app.goto("/torrents")
    TorrentsPage(page).expect_loaded()


def test_add_and_create_modals(app: AppShell, page: Page) -> None:
    app.goto("/torrents")
    torrents = TorrentsPage(page)
    torrents.expect_loaded()
    torrents.open_add()
    torrents.close_modal()
    torrents.open_create()
    torrents.close_modal()


def test_topbar_menus_receive_pointer_above_bulk_bar(app: AppShell, page: Page) -> None:
    app.goto("/torrents")
    TorrentsPage(page).expect_loaded()
    page.get_by_test_id("torrents-bulk-action-bar").scroll_into_view_if_needed()
    for label, selector in (
        ("Locale", ".locale-menu__content"),
        ("Server menu", ".server-menu__content"),
    ):
        page.get_by_label(label, exact=True).click()
        menu = page.locator(selector)
        expect(menu).to_be_visible()
        box = menu.bounding_box()
        assert box is not None
        # Playwright's trial click performs visibility, stability and pointer
        # interception checks without dispatching the click or evaluating JS.
        menu.click(trial=True, position={"x": box["width"] / 2, "y": min(8, box["height"] / 2)})


@pytest.mark.parametrize(("width", "height"), [(1280, 720), (390, 844)], ids=["desktop", "phone"])
def test_details_open_over_the_page(app: AppShell, page: Page, width: int, height: int) -> None:
    row = TorrentsPage(page).open_with_sample(app)
    page.set_viewport_size({"width": width, "height": height})
    before = row.bounding_box()
    row.get_by_text(SAMPLE_NAME).click()
    side = page.locator(".drawer-side")
    expect(side.get_by_role("heading", name=SAMPLE_NAME)).to_be_in_viewport(ratio=1)
    # The panel lies over the whole window and leaves the list where it was.
    assert side.bounding_box() == {"x": 0, "y": 0, "width": width, "height": height}
    assert row.bounding_box() == before
    # This click needs the panel above the top bar.
    side.get_by_role("button", name="Cancel").first.click()
    expect(side).to_be_hidden()
    row.get_by_text(SAMPLE_NAME).click()
    expect(side.get_by_role("heading", name=SAMPLE_NAME)).to_be_in_viewport(ratio=1)


def test_row_menu_opens_without_the_details(app: AppShell, page: Page) -> None:
    row = TorrentsPage(page).open_with_sample(app)
    row.get_by_role("button", name="More").locator("svg").click()
    row.get_by_role("button", name="Rate").click()
    dialog = page.locator(".modal-box")
    expect(
        dialog.get_by_role("textbox").or_(dialog.get_by_role("spinbutton")).first
    ).to_be_visible()
    expect(page.locator(".drawer-side")).to_be_hidden()


def test_bulk_bar_stays_below_the_top_bar(app: AppShell, page: Page) -> None:
    row = TorrentsPage(page).open_with_sample(app)
    # A low window, so that a page with one torrent scrolls far enough.
    page.set_viewport_size({"width": 1280, "height": 300})
    row.get_by_role("checkbox").click()
    page.mouse.move(700, 200)
    page.mouse.wheel(0, 1000)
    expect(page.get_by_label("Search torrents")).not_to_be_in_viewport()
    topbar_box = page.locator("#layout-topbar").bounding_box()
    bar_box = page.get_by_test_id("torrents-bulk-action-bar").bounding_box()
    assert topbar_box is not None and bar_box is not None
    assert bar_box["y"] >= topbar_box["y"] + topbar_box["height"]


def test_detail_route(app: AppShell, page: Page) -> None:
    identifier = str(uuid.uuid4())
    app.goto("/torrents/" + identifier)
    expect(page).to_have_url(re.compile("/torrents/" + identifier + "$"))
    # Toast notifications also have status roles. Only the loading indicator
    # is evidence that the detail drawer has begun opening.
    spinner = page.locator('.loading[role="status"]')
    overview = page.get_by_role("tab", name="Overview")
    eventually(
        lambda: spinner.is_visible() or overview.is_visible(), "torrent detail loading or overview"
    )


def test_not_found(app: AppShell, page: Page) -> None:
    app.goto("/definitely-not-a-route")
    expect(page.get_by_text("Not found", exact=True)).to_be_visible()
