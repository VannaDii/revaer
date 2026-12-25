"""Torrent list and modal controls use the existing accessible selectors."""

import re
from typing import Final

from playwright.sync_api import Locator, Page, Route, expect

from tests.pages.app_shell import AppShell

SAMPLE_NAME: Final = "Sample Film 2160p"
SAMPLE_ID: Final = "0b6f2d1c-58f4-4f0e-9d0a-6c1f7e2a9b35"
SAMPLE: Final = {
    "id": SAMPLE_ID,
    "name": SAMPLE_NAME,
    "state": {"kind": "downloading"},
    "progress": {
        "bytes_downloaded": 3_000_000_000,
        "bytes_total": 8_000_000_000,
        "percent_complete": 37.5,
        "eta_seconds": 900,
    },
    "rates": {"download_bps": 5_500_000, "upload_bps": 250_000, "ratio": 0.1},
    "sequential": False,
    "tags": ["films"],
    "trackers": ["https://tracker.example.org/announce"],
    "download_dir": "/downloads/films",
    "added_at": "2026-01-05T10:00:00Z",
    "last_updated": "2026-01-05T10:15:00Z",
}
SAMPLE_FILE: Final = {
    "index": 0,
    "path": "Sample Film 2160p.mkv",
    "size_bytes": 8_000_000_000,
    "bytes_completed": 3_000_000_000,
    "priority": "normal",
    "selected": True,
}


class TorrentsPage:
    def __init__(self, page: Page) -> None:
        self.page = page

    def expect_loaded(self) -> None:
        expect(self.page.get_by_label("Search torrents")).to_be_visible()
        for label in ("Add", "Create torrent"):
            expect(self.page.get_by_role("button", name=label)).to_be_visible()
        expect(self.page.get_by_role("columnheader", name="Name")).to_be_visible()
        expect(self.page.locator("#layout-topbar .breadcrumbs")).to_have_count(0)

    def open_add(self) -> None:
        self.page.get_by_role("button", name="Add").click()
        expect(self.page.get_by_role("heading", name="Add torrent")).to_be_visible()

    def open_create(self) -> None:
        self.page.get_by_role("button", name="Create torrent").click()
        expect(self.page.get_by_role("heading", name="Create torrent")).to_be_visible()

    def close_modal(self) -> None:
        close = self.page.get_by_role("button", name="Close modal")
        close.click()
        expect(close).to_be_hidden()

    def open_with_sample(self, app: AppShell) -> Locator:
        """Show the list with one torrent, which the server does not have, and return its row."""

        def answer(route: Route) -> None:
            if route.request.resource_type == "document":
                route.continue_()
            elif route.request.url.endswith(SAMPLE_ID):
                route.fulfill(json={**SAMPLE, "files": [SAMPLE_FILE]})
            else:
                route.fulfill(json={"torrents": [SAMPLE]})

        self.page.route(re.compile(rf"/v1/torrents(/{SAMPLE_ID})?(\?.*)?$"), answer)
        with self.page.expect_response(re.compile(r"/v1/torrents(\?.*)?$")):
            app.goto("/settings")
        app.navigate("Torrents")
        # The details panel has table rows too, but none with this checkbox.
        select = self.page.get_by_role("checkbox", name="Select torrent")
        row = self.page.get_by_role("row").filter(has=select)
        expect(row).to_be_visible()
        return row
