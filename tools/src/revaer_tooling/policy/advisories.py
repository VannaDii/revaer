"""Expiring advisory exceptions, shared by policy and audit task boundaries.

`deny.toml` holds the only exception list. Every other advisory-ignore input must
exist and stay empty, so an audit tool cannot fall back to a user's own file.
"""

import re
import tomllib
from dataclasses import dataclass
from datetime import date, timedelta

MAXIMUM_EXCEPTION_DAYS = 90
ADVISORY_ID = re.compile(r"RUSTSEC-[0-9]{4}-[0-9]{4}")
REASON = re.compile(r"(?P<cause>.*[^\s;])\s*; expires (?P<expiry>[0-9]{4}-[0-9]{2}-[0-9]{2})")


@dataclass(frozen=True)
class AdvisoryInputs:
    """File contents; `None` records a missing file."""

    secignore: str | None
    deny: str | None
    cargo_audit: str | None


@dataclass(frozen=True)
class AdvisoryReview:
    exceptions: tuple[str, ...]
    failures: tuple[str, ...]


def entry_failure(entry: object, today: date) -> str | None:
    if not isinstance(entry, dict) or set(entry) != {"id", "reason"}:
        return "must be a table with exactly id and reason"
    advisory, reason = entry["id"], entry["reason"]
    if not isinstance(advisory, str) or not ADVISORY_ID.fullmatch(advisory):
        return "must name one RUSTSEC advisory id"
    match = REASON.fullmatch(reason) if isinstance(reason, str) else None
    if match is None:
        return "reason must read '<why>; expires YYYY-MM-DD'"
    try:
        expiry = date.fromisoformat(match["expiry"])
    except ValueError:
        return f"has an invalid expiry date: {match['expiry']}"
    if expiry < today:
        return f"expired after {expiry}; update the dependency or review the exception"
    if expiry > today + timedelta(days=MAXIMUM_EXCEPTION_DAYS):
        return f"expires more than {MAXIMUM_EXCEPTION_DAYS} days from today: {expiry}"
    return None


def advisory_review(inputs: AdvisoryInputs, today: date) -> AdvisoryReview:
    failures: list[str] = []
    if inputs.secignore != "":
        failures.append(".secignore must exist and remain empty")
    try:
        audit = tomllib.loads(inputs.cargo_audit or "")
    except tomllib.TOMLDecodeError:
        audit = {}
    if audit != {"advisories": {"ignore": []}}:
        failures.append(".cargo/audit.toml must contain exactly [advisories] ignore = []")
    try:
        configuration = tomllib.loads(inputs.deny or "")
    except tomllib.TOMLDecodeError as error:
        return AdvisoryReview((), (*failures, f"deny.toml is invalid: {error}"))
    advisories = configuration.get("advisories")
    entries = advisories.get("ignore") if isinstance(advisories, dict) else None
    if not isinstance(entries, list):
        return AdvisoryReview((), (*failures, "deny.toml must define an [advisories].ignore list"))
    exceptions: list[str] = []
    for position, entry in enumerate(entries, 1):
        name = entry.get("id", "") if isinstance(entry, dict) else entry
        label = f"deny.toml [advisories].ignore entry {position} ({name})"
        failure = entry_failure(entry, today)
        if failure is not None:
            failures.append(f"{label} {failure}")
        elif name in exceptions:
            failures.append(f"{label} repeats an earlier advisory")
        else:
            exceptions.append(str(name))
    return AdvisoryReview(tuple(exceptions), tuple(failures))
