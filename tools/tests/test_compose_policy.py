"""The compose file that people install from follows the tested database pin."""

import subprocess
from pathlib import Path

import pytest
from revaer_tooling.assignments import literal_assignments
from revaer_tooling.cli import make_context
from revaer_tooling.context import Options
from revaer_tooling.errors import ToolingError
from revaer_tooling.tasks.policy import ComposePolicy

ROOT = Path(__file__).parents[2]
BUILD_INPUTS = ".github/build-inputs.env"


def test_compose_follows_the_tested_pin_and_keeps_postgres_private(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    subprocess.run(["git", "init", str(tmp_path)], check=True, capture_output=True, timeout=10)
    source = (ROOT / "compose.yaml").read_text()
    inputs = (ROOT / BUILD_INPUTS).read_text()
    pins = literal_assignments(inputs, "build inputs")
    (tmp_path / "tools/src/revaer_tooling").mkdir(parents=True)
    (tmp_path / "tools/src/revaer_tooling/cli.py").touch()
    (tmp_path / ".github").mkdir()
    (tmp_path / BUILD_INPUTS).write_text(inputs)
    compose = tmp_path / "compose.yaml"
    compose.write_text(source)
    monkeypatch.chdir(tmp_path)
    context = make_context(Options())
    ComposePolicy.run(context)

    # Moving the tested default without the compose file is the drift to catch.
    (tmp_path / BUILD_INPUTS).write_text(
        inputs.replace(pins["POSTGRES_REBASELINE_IMAGE"], pins["POSTGRES_NEWEST_IMAGE"])
    )
    with pytest.raises(ToolingError, match="POSTGRES_REBASELINE_IMAGE"):
        ComposePolicy.run(context)
    (tmp_path / BUILD_INPUTS).write_text(inputs)
    compose.write_text(
        source.replace("  postgres:\n", '  postgres:\n    ports: ["5432:5432"]\n', 1)
    )
    with pytest.raises(ToolingError, match="published to the host"):
        ComposePolicy.run(context)
