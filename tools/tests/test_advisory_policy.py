"""Exercise expiring advisory exceptions through policy, audit and deny."""

from collections.abc import Callable
from dataclasses import replace
from datetime import UTC, datetime, timedelta, timezone
from pathlib import Path

import pytest
from revaer_tooling.cli import make_context
from revaer_tooling.context import Context, Options
from revaer_tooling.errors import ToolingError
from revaer_tooling.tasks.build import Audit, Deny, ToolingAudit
from revaer_tooling.tasks.policy import AdvisoryPolicy

LAST_DAY = datetime(2027, 3, 24, 23, 59, 59, tzinfo=UTC)
CHRONO = "RUSTSEC-2026-0543"
OTHER = "RUSTSEC-2026-0486"
EMPTY = "[advisories]\nignore = []\n"
TASKS = (AdvisoryPolicy, Audit, Deny)

type Entrypoint = type[AdvisoryPolicy | Audit | Deny]
type Checkout = Callable[[datetime], Context]


def entry(advisory: str = CHRONO, reason: str = "unmaintained; expires 2027-03-24") -> str:
    return f'{{ id = "{advisory}", reason = "{reason}" }}'


def ignoring(*entries: str) -> str:
    return f"[advisories]\nignore = [{', '.join(entries)}]\n"


def cargo_calls(root: Path) -> list[str]:
    log = root / "cargo-calls"
    return log.read_text().splitlines() if log.exists() else []


@pytest.fixture
def checkout(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Checkout:
    """Create a checkout whose `cargo` records the arguments the real tool would get."""
    for name in (".git", ".cargo", "bin", "tools/src/revaer_tooling"):
        (tmp_path / name).mkdir(parents=True)
    (tmp_path / "tools/src/revaer_tooling/cli.py").touch()
    (tmp_path / ".secignore").touch()
    (tmp_path / ".cargo/audit.toml").write_text(EMPTY)
    (tmp_path / "deny.toml").write_text(ignoring(entry()))
    cargo = tmp_path / "bin/cargo"
    cargo.write_text(f'#!/bin/sh\necho "$*" >> "{tmp_path}/cargo-calls"\n')
    cargo.chmod(0o755)
    monkeypatch.setenv("PATH", f"{tmp_path / 'bin'}:/usr/bin:/bin")
    monkeypatch.chdir(tmp_path)
    # The Python dependency audit needs the network and has its own tests.
    monkeypatch.setattr(ToolingAudit, "run", staticmethod(AdvisoryPolicy.run))
    return lambda now: replace(make_context(Options()), invoked_at=now)


@pytest.mark.parametrize("task", TASKS)
def test_exception_holds_through_its_last_utc_day_and_then_fails(
    checkout: Checkout, tmp_path: Path, task: Entrypoint
) -> None:
    expected = {
        AdvisoryPolicy: [],
        Audit: [f"audit --deny warnings --ignore {CHRONO}"],
        Deny: ["deny check"],
    }[task]
    task.run(checkout(LAST_DAY - timedelta(days=1)))
    task.run(checkout(LAST_DAY))
    assert cargo_calls(tmp_path) == expected * 2
    for expired in (
        LAST_DAY + timedelta(seconds=1),
        # The same instant is still March 24 in this zone; the UTC day decides.
        (LAST_DAY + timedelta(seconds=1)).astimezone(timezone(timedelta(hours=-8))),
    ):
        with pytest.raises(ToolingError, match=f"{CHRONO}.*expired after 2027-03-24"):
            task.run(checkout(expired))
    assert cargo_calls(tmp_path) == expected * 2


def test_audit_ignores_exactly_the_listed_advisories(checkout: Checkout, tmp_path: Path) -> None:
    (tmp_path / "deny.toml").write_text(ignoring(entry(), entry(OTHER)))
    Audit.run(checkout(LAST_DAY))
    (tmp_path / "deny.toml").write_text(EMPTY)
    Audit.run(checkout(LAST_DAY))
    assert cargo_calls(tmp_path) == [
        f"audit --deny warnings --ignore {CHRONO} --ignore {OTHER}",
        "audit --deny warnings",
    ]


@pytest.mark.parametrize("task", TASKS)
@pytest.mark.parametrize(
    ("name", "content", "failure"),
    [
        ("deny.toml", ignoring(f'"{CHRONO}"'), "exactly id and reason"),
        ("deny.toml", ignoring(f'{{ id = "{CHRONO}" }}'), "exactly id and reason"),
        ("deny.toml", ignoring('{ reason = "x; expires 2027-03-24" }'), "exactly id and reason"),
        ("deny.toml", ignoring('{ crate = "a@1", reason = "x" }'), "exactly id and reason"),
        (
            "deny.toml",
            ignoring(
                f'{{ id = "{CHRONO}", reason = "x; expires 2027-03-24", expires = "2030-01-01" }}'
            ),
            "exactly id and reason",
        ),
        ("deny.toml", ignoring(entry("RUSTSEC-1")), "one RUSTSEC advisory id"),
        ("deny.toml", ignoring(entry(f"{CHRONO} --db x")), "one RUSTSEC advisory id"),
        ("deny.toml", ignoring(entry(), entry()), "repeats an earlier advisory"),
        ("deny.toml", ignoring(entry(reason="")), "reason must read"),
        ("deny.toml", ignoring(entry(reason="unmaintained")), "reason must read"),
        ("deny.toml", ignoring(entry(reason="; expires 2027-03-24")), "reason must read"),
        ("deny.toml", ignoring(entry(reason="x; expires 24-03-2027")), "reason must read"),
        ("deny.toml", ignoring(entry(reason="x; expires 2027-02-30")), "invalid expiry date"),
        ("deny.toml", "[advisories]\n", "must define"),
        ("deny.toml", '[advisories]\nignore = ""\n', "must define"),
        ("deny.toml", "advisories = []\n", "must define"),
        ("deny.toml", "", "must define"),
        ("deny.toml", "invalid TOML", "deny.toml is invalid"),
        ("deny.toml", None, "must define"),
        (".secignore", f"{CHRONO}\n", ".secignore must exist"),
        (".secignore", None, ".secignore must exist"),
        (".cargo/audit.toml", f'[advisories]\nignore = ["{OTHER}"]\n', "audit.toml must contain"),
        (".cargo/audit.toml", f'{EMPTY}severity_threshold = "high"\n', "audit.toml must contain"),
        (".cargo/audit.toml", "", "audit.toml must contain"),
        (".cargo/audit.toml", None, "audit.toml must contain"),
    ],
)
def test_other_ignore_inputs_and_malformed_entries_stop_before_any_audit(
    checkout: Checkout,
    tmp_path: Path,
    task: Entrypoint,
    name: str,
    content: str | None,
    failure: str,
) -> None:
    (tmp_path / name).unlink()
    if content is not None:
        (tmp_path / name).write_text(content)
    with pytest.raises(ToolingError, match=failure):
        task.run(checkout(LAST_DAY))
    assert not cargo_calls(tmp_path)


def test_expiry_is_at_most_ninety_days_out(checkout: Checkout) -> None:
    AdvisoryPolicy.run(checkout(LAST_DAY - timedelta(days=90)))
    with pytest.raises(ToolingError, match="more than 90 days"):
        AdvisoryPolicy.run(checkout(LAST_DAY - timedelta(days=91)))
