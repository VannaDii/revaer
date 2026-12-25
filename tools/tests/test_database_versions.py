"""The version task gives each server to the application test that belongs to it."""

import sys
from dataclasses import replace
from pathlib import Path

import pytest
from fixtures.database import ProofDocker
from revaer_tooling.cli import COMMANDS, make_context
from revaer_tooling.context import Context, Options
from revaer_tooling.database.contract import PostgresPin
from revaer_tooling.database.postgres import ProofDatabase
from revaer_tooling.errors import ToolingError
from revaer_tooling.external.postgres import ProofContainerArgs
from revaer_tooling.external.rust import Cargo
from revaer_tooling.process import Completed, Invocation
from test_external import RecordingRunner

ROOT = Path(__file__).parents[2]
PASSED = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out\n"


class VersionDocker(ProofDocker):
    def __init__(self, root: Path) -> None:
        super().__init__(root)
        self.verified: list[PostgresPin] = []
        self.started: list[str] = []

    def verify_image(self, pin: PostgresPin) -> None:
        self.verified.append(pin)

    def create(self, args: ProofContainerArgs) -> str:
        self.started.append(args.pin.version)
        return super().create(args)


class CargoRunner(RecordingRunner):
    """Record which application test ran while which server was up."""

    def __init__(self, docker: VersionDocker, outputs: list[str]) -> None:
        super().__init__()
        self.docker, self.outputs = docker, outputs
        self.runs: list[tuple[str, str, bool]] = []

    def run(self, invocation: Invocation) -> Completed:
        env, arguments = invocation.env, tuple(invocation.argv)
        assert env["DATABASE_URL"] == env["REVAER_TEST_DATABASE_URL"]
        assert env["DATABASE_URL"].startswith("postgresql://postgres:")
        separator = arguments.index("--")
        assert arguments[separator:] == ("--", "--exact", "--include-ignored")
        self.runs.append(
            (self.docker.started[-1], arguments[separator - 1].split("::")[-1], self.docker.exists)
        )
        return Completed(0, self.outputs.pop(0))


def prepare(root: Path, outputs: list[str]) -> tuple[Context, VersionDocker, CargoRunner]:
    context = replace(make_context(Options()), root=root)
    context.fs.write_bytes(
        root / ".github/build-inputs.env", (ROOT / ".github/build-inputs.env").read_bytes()
    )
    docker = VersionDocker(root)
    runner = CargoRunner(docker, outputs)
    tokens = iter(f"{number:032x}" for number in range(1, 9))
    databases = ProofDatabase(docker, context.fs, lambda _: None, lambda: next(tokens))
    tools = replace(
        context.tools, cargo=Cargo(sys.executable, runner, root, {}), proof_databases=databases
    )
    return replace(context, tools=tools), docker, runner


def test_newest_release_starts_and_older_release_is_refused(tmp_path: Path) -> None:
    context, docker, cargo = prepare(tmp_path, [PASSED, PASSED])
    result = COMMANDS["db-version-test"](context)
    assert cargo.runs == [
        ("19.0", "e2e_serving_joins_runtime_on_unix_shutdown_signals", True),
        ("17.12", "older_postgres_is_refused_by_startup_and_by_the_schema", True),
    ]
    assert [pin.version for pin in docker.verified] == ["19.0", "17.12"]
    assert result.message == "Revaer starts on PostgreSQL 19.0 and refuses 17.12"
    assert not docker.exists


@pytest.mark.parametrize("ran", (0, 1))
def test_a_version_test_that_matches_nothing_fails_and_removes_its_server(
    tmp_path: Path, ran: int
) -> None:
    empty = PASSED.replace("1 passed", "0 passed")
    context, docker, _ = prepare(tmp_path, [PASSED] * ran + [empty])
    with pytest.raises(ToolingError, match="did not run and pass"):
        COMMANDS["db-version-test"](context)
    assert len(docker.started) == ran + 1
    assert not docker.exists
