"""Pinned stylesheet tools: installation, the check before Trunk, and real output.

Shell fixtures stand in for the native programs where a failure must be forced.
The last test runs the real pinned Tailwind program and daisyUI bundle.
"""

import hashlib
import json
import os
import re
import shutil
import subprocess
from dataclasses import dataclass, field
from pathlib import Path

import pytest
from revaer_tooling.cli import make_context
from revaer_tooling.context import Options
from revaer_tooling.errors import ToolingError
from revaer_tooling.external.curl import Curl
from revaer_tooling.external.rust import DevelopmentArgs, Trunk, TrunkServeArgs
from revaer_tooling.external.stylesheet import BUNDLE, Stylesheet
from revaer_tooling.filesystem import FileSystem
from revaer_tooling.process import Completed, Invocation, ProcessRunner, RunningProcess

SOURCE = Path(__file__).resolve().parents[2]
GOOD = "#!/bin/sh\necho 'tailwindcss v4.3.5'\n"
DAISY = "// daisyUI fixture\n"


@dataclass
class Downloads:
    """Curl boundary: records requests and writes the served bytes."""

    served: dict[str, str]
    requests: list[Invocation] = field(default_factory=list)

    def run(self, invocation: Invocation) -> Completed:
        if "--url" not in invocation.argv:
            return ProcessRunner(lambda message: None).run(invocation)
        self.requests.append(invocation)
        arguments = invocation.argv
        url = arguments[arguments.index("--url") + 1]
        name = "daisyui" if url.endswith("/daisyui.mjs") else "tailwindcss"
        Path(arguments[arguments.index("--output") + 1]).write_text(self.served[name])
        return Completed(0, "")

    def start(self, invocation: Invocation) -> RunningProcess:
        return ProcessRunner(lambda message: None).start(invocation)


@dataclass
class Fixture:
    root: Path
    base: Path
    downloads: Downloads
    stylesheet: Stylesheet
    trunk: Trunk

    @property
    def program(self) -> Path:
        return self.base / "tailwindcss-4.3.5/tailwindcss"

    @property
    def bundle(self) -> Path:
        return self.base / "daisyui-5.8.3/daisyui.mjs"

    def started(self) -> list[dict[str, str]]:
        log = self.root / "trunk-started"
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []


def configured(tmp_path: Path, program: str = GOOD) -> Fixture:
    root, base = tmp_path / "checkout", tmp_path / "home/stylesheet"
    (root / "tools").mkdir(parents=True)
    (root / "crates/revaer-ui").mkdir(parents=True)

    def digest(value: str) -> str:
        return hashlib.sha256(value.encode()).hexdigest()

    (root / "tools/versions.toml").write_text(
        f'[tailwindcss]\nversion="4.3.5"\n[tailwindcss.sha256]\nlinux-x64="{digest(program)}"\n'
        f'[daisyui]\nversion="5.8.3"\nsha256="{digest(DAISY)}"\n'
    )
    binaries = tmp_path / "bin"
    binaries.mkdir()
    trunk = binaries / "trunk"
    trunk.write_text(
        "#!/bin/sh\n"
        'printf \'{"found":"%s","version":"%s"}\\n\' '
        '"$(command -v tailwindcss)" "$TRUNK_TOOLS_TAILWINDCSS" '
        f">> '{root}/trunk-started'\n"
    )
    trunk.chmod(0o755)
    # A developer may already have another Tailwind on PATH. Trunk must not find it.
    other = binaries / "tailwindcss"
    other.write_text("#!/bin/sh\necho 'tailwindcss v4.3.4'\n")
    other.chmod(0o755)
    environment = {"PATH": os.pathsep.join((str(binaries), "/usr/bin", "/bin"))}
    downloads = Downloads({"tailwindcss": program, "daisyui": DAISY})
    stylesheet = Stylesheet(
        Curl("curl", downloads, root, environment), FileSystem(), base, "linux", "x86_64"
    )
    return Fixture(
        root,
        base,
        downloads,
        stylesheet,
        Trunk("trunk", ProcessRunner(lambda message: None), root, environment, stylesheet),
    )


def start_every_way(fixture: Fixture) -> None:
    trunk, log = fixture.trunk, fixture.root / "ui.log"
    trunk.build()
    trunk.serve()
    trunk.start(TrunkServeArgs(8080, "http://127.0.0.1:7070", log)).wait()
    trunk.development(DevelopmentArgs("postgres://fixture.invalid/x", "info", log, "a")).wait()


def test_install_verifies_reuses_and_repairs_the_pinned_files(tmp_path: Path) -> None:
    fixture = configured(tmp_path)
    fixture.stylesheet.install()
    assert fixture.program.read_text() == GOOD and os.access(fixture.program, os.X_OK)
    assert fixture.bundle.read_text() == DAISY
    urls = [call.argv[call.argv.index("--url") + 1] for call in fixture.downloads.requests]
    assert urls == [
        "https://github.com/tailwindlabs/tailwindcss/releases/download/v4.3.5/tailwindcss-linux-x64",
        "https://github.com/saadeghi/daisyui/releases/download/v5.8.3/daisyui.mjs",
    ]
    fixture.stylesheet.install()
    assert len(fixture.downloads.requests) == 2
    fixture.program.write_text("changed")
    fixture.stylesheet.install()
    assert len(fixture.downloads.requests) == 3
    assert fixture.program.read_text() == GOOD


@pytest.mark.parametrize("name", ("tailwindcss", "daisyui"))
def test_a_download_with_another_hash_leaves_nothing_usable(tmp_path: Path, name: str) -> None:
    fixture = configured(tmp_path)
    fixture.downloads.served[name] = "tampered"
    with pytest.raises(ToolingError, match="SHA-256 mismatch"):
        fixture.stylesheet.install()
    path = fixture.program if name == "tailwindcss" else fixture.bundle
    assert [entry.name for entry in path.parent.iterdir()] == [".install.lock"]
    with pytest.raises(ToolingError, match="run rv setup"):
        fixture.trunk.build()
    assert not fixture.started()


def test_every_trunk_start_uses_the_verified_program_and_bundle(tmp_path: Path) -> None:
    fixture = configured(tmp_path)
    fixture.stylesheet.install()
    start_every_way(fixture)
    assert fixture.started() == [{"found": str(fixture.program), "version": "4.3.5"}] * 4
    assert (fixture.root / BUNDLE).read_text() == DAISY


@pytest.mark.parametrize(
    ("program", "message"),
    (
        ("#!/bin/sh\nexit 3\n", "exit"),
        ("#!/missing/interpreter\n", "Cannot start"),
        ("#!/bin/sh\necho 'tailwindcss v4.3.4'\n", r"4\.3\.4 found; 4\.3\.5 required"),
    ),
    ids=("fails", "cannot-run", "other-version"),
)
def test_a_program_that_fails_or_reports_another_version_stops_before_trunk(
    tmp_path: Path, program: str, message: str
) -> None:
    fixture = configured(tmp_path, program)
    fixture.stylesheet.install()
    log = fixture.root / "ui.log"
    trunk = fixture.trunk
    for start in (
        trunk.build,
        trunk.serve,
        lambda: trunk.start(TrunkServeArgs(8080, "http://127.0.0.1:7070", log)),
        lambda: trunk.development(DevelopmentArgs("postgres://x.invalid/x", "info", log, "a")),
    ):
        with pytest.raises(ToolingError, match=message):
            start()
    assert not fixture.started()


@pytest.mark.parametrize("name", ("tailwindcss", "daisyui"))
def test_a_file_changed_after_install_stops_before_trunk(tmp_path: Path, name: str) -> None:
    fixture = configured(tmp_path)
    fixture.stylesheet.install()
    path = fixture.program if name == "tailwindcss" else fixture.bundle
    path.write_text(path.read_text() + "\n")
    with pytest.raises(ToolingError, match="missing or changed"):
        fixture.trunk.build()
    assert not fixture.started()


def test_unsupported_hosts_and_incomplete_pins_are_refused(tmp_path: Path) -> None:
    fixture = configured(tmp_path)
    other = Stylesheet(fixture.stylesheet.curl, FileSystem(), fixture.base, "linux", "riscv64")
    with pytest.raises(ToolingError, match="No pinned Tailwind program"):
        other.install()
    versions = fixture.root / "tools/versions.toml"
    original = versions.read_text()
    for source, message in (
        (original.replace('"4.3.5"', '"4"'), "exact three-part"),
        (re.sub(r'linux-x64="\w+"', 'linux-x64="abc"', original), "need a SHA-256"),
        (original.partition("[daisyui]")[0], "no stylesheet pin"),
    ):
        versions.write_text(source)
        with pytest.raises(ToolingError, match=message):
            fixture.stylesheet.install()
    assert not fixture.downloads.requests


def run_time_classes(source: Path) -> set[str]:
    """Every class the components assemble from a prefix and a colour or size."""
    foundations = (source / "components/daisy/foundations.rs").read_text()
    code = "\n".join(path.read_text() for path in source.rglob("*.rs"))

    def names(function: str) -> list[str]:
        body = foundations.partition(f"pub const fn {function}(self)")[2].partition("\n    }\n")[0]
        return re.findall(r'=> "([\w-]+)"', body)

    colours, sizes = names("as_str"), names("suffix")
    toned = set(re.findall(r'tone_class\(\s*"([\w-]+)"', code))
    sized = set(re.findall(r'with_prefix\(\s*"([\w-]+)"', code))
    icons = set(re.findall(r'\bsize=(?:"|\{Some\(AttrValue::from\(")([\d.]+)"', code))
    assert colours and sizes and toned and sized and icons
    return (
        {f"{prefix}-{colour}" for prefix in toned for colour in colours}
        | {f"{prefix}-{size}" for prefix in sized for size in sizes}
        | {f"size-{size}" for size in icons}
    )


def test_built_stylesheet_has_every_class_assembled_at_run_time(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.chdir(SOURCE)
    installed = make_context(Options()).tools.stylesheet
    ui = tmp_path / "crates/revaer-ui"
    (tmp_path / "tools").mkdir()
    shutil.copy(SOURCE / "tools/versions.toml", tmp_path / "tools/versions.toml")
    shutil.copytree(SOURCE / "crates/revaer-ui/src", ui / "src")
    shutil.copy(SOURCE / "crates/revaer-ui/tailwind.css", ui / "tailwind.css")
    stylesheet = Stylesheet(
        Curl("curl", ProcessRunner(lambda message: None), tmp_path, dict(os.environ)),
        FileSystem(),
        installed.base,
        installed.system,
        installed.machine,
    )
    subprocess.run(
        ["tailwindcss", "--input", "tailwind.css", "--output", "built.css"],
        cwd=ui,
        env={**os.environ, **stylesheet.prepare()},
        check=True,
        capture_output=True,
        timeout=120,
    )
    built = (ui / "built.css").read_text()
    defined = {name.replace("\\", "") for name in re.findall(r"\.((?:\\.|[\w-])+)", built)}
    expected = run_time_classes(ui / "src")
    assert {"btn-primary", "input-sm", "size-4.5"} <= expected
    # daisyUI has alert styles for the four status colours only.
    unstyled = {f"alert-{colour}" for colour in ("primary", "secondary", "accent", "neutral")}
    assert expected - defined == unstyled
