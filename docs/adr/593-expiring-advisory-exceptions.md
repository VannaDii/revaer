# Expiring advisory exceptions

- Status: Accepted
- Date: 2026-12-24
- Operator approval: 2026-12-24, in the operator's words: “Track all deps with issues as exception wit ha 90-day exception expiration. Every 90-days we’ll check for updates and see if we can whittle down the list to 0 eventually.”
- Context:
  - Advisory exceptions were forbidden, so one dependency without a fix blocked every pull request.
  - `cargo-deny` and `cargo-audit` read separate ignore lists and neither has an expiry field.
- Decision:
  - Update every flagged dependency that has a fix. Only a dependency without one gets an exception.
  - `[advisories].ignore` in `deny.toml` is the only list. Each entry names its advisory and ends its reason with `; expires YYYY-MM-DD`, at most 90 days out. The date is the last valid day in UTC.
  - `rv policy`, `rv audit` and `rv deny` reject malformed and expired entries. `rv audit` passes the validated ids to `cargo-audit`.
  - `.secignore` and `.cargo/audit.toml` stay in place without ignores. Without the latter, `cargo-audit` falls back to the file in the user's Cargo home.
- Current exceptions:
  - `RUSTSEC-2026-0543`: `chrono` is unmaintained and has no fixed release. Expires 2027-03-24.
- Consequences:
  - Pull requests can merge while an upstream project has no fix, and the list is reviewed at least every 90 days.
  - An expired entry fails every pull request until the dependency is updated or the operator's review renews it.
- Follow-up:
  - Remove or review the `chrono` exception by 2027-03-24.
