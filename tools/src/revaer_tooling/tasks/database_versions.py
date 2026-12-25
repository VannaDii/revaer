"""Start the application on the PostgreSQL releases around its supported range."""

from dataclasses import dataclass
from pathlib import Path

from ..context import Context, TaskResult
from ..database.contract import (
    BUILD_INPUTS,
    PostgresPin,
    SupportedVersions,
    assignments,
    owned_path,
)
from ..external.rust import ServerVersionTest
from .base import Task


@dataclass(frozen=True)
class VersionScope:
    output: Path
    postgres: PostgresPin


class DatabaseVersionTest(Task):
    """Every other test covers the default release; this covers the newest and an older one."""

    @staticmethod
    def run(context: Context) -> TaskResult:
        versions = SupportedVersions.load(assignments(context.root, context.fs, BUILD_INPUTS))
        output = owned_path(context.root, "target/postgres-versions")
        native = context.tools.proof_databases
        for pin, selected in (
            (versions.newest, ServerVersionTest.STARTS),
            (versions.unsupported, ServerVersionTest.REFUSES),
        ):
            native.docker.verify_image(pin)
            with native.open(
                VersionScope(output, pin), user="postgres", database="postgres", publish=True
            ) as connection:
                url = connection.url()
                result = context.tools.cargo.server_version_test(
                    selected, {"REVAER_TEST_DATABASE_URL": url, "DATABASE_URL": url}
                )
            context.emit(result.stdout)
        return TaskResult(
            f"Revaer starts on PostgreSQL {versions.newest.version} "
            f"and refuses {versions.unsupported.version}"
        )
