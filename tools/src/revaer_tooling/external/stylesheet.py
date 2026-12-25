"""Pinned Tailwind program and daisyUI bundle behind the UI stylesheet.

Trunk runs the `tailwindcss` it finds on PATH, but downloads its own copy without
a hash check when that program fails or reports another version. This adapter
therefore proves the pinned program before every Trunk start and tells Trunk the
exact version, so the unchecked download is never reached.
"""

import hashlib
import os
import re
import tomllib
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path

from ..errors import ToolingError
from ..filesystem import FileSystem
from .base import ExternalTool
from .curl import Curl, DownloadArgs

PLATFORMS = {
    ("linux", "x86_64"): "linux-x64",
    ("linux", "aarch64"): "linux-arm64",
    ("linux", "arm64"): "linux-arm64",
    ("darwin", "x86_64"): "macos-x64",
    ("darwin", "arm64"): "macos-arm64",
}
BUNDLE = Path("crates/revaer-ui/daisyui.mjs")


@dataclass(frozen=True)
class PinnedFile:
    url: str
    sha256: str
    path: Path
    maximum_bytes: int
    mode: int


class Stylesheet:
    def __init__(self, curl: Curl, fs: FileSystem, base: Path, system: str, machine: str) -> None:
        self.curl, self.fs, self.base = curl, fs, base
        self.system, self.machine = system, machine

    def _pins(self) -> tuple[str, PinnedFile, PinnedFile]:
        pins = tomllib.loads(self.fs.read(self.curl.root / "tools/versions.toml"))
        platform = PLATFORMS.get((self.system, self.machine))
        if platform is None:
            raise ToolingError(
                f"No pinned Tailwind program for {self.system} {self.machine}; "
                "see tailwindcss in tools/versions.toml"
            )
        try:
            tailwind, daisyui = pins["tailwindcss"], pins["daisyui"]
            version, bundle_version = tailwind["version"], daisyui["version"]
            checksums = (tailwind["sha256"][platform], daisyui["sha256"])
        except KeyError as error:
            raise ToolingError(f"tools/versions.toml has no stylesheet pin for {error}") from error
        if not all(re.fullmatch(r"\d+\.\d+\.\d+", value) for value in (version, bundle_version)):
            raise ToolingError("Tailwind and daisyUI pins must be exact three-part versions")
        if not all(re.fullmatch(r"[a-f0-9]{64}", value) for value in checksums):
            raise ToolingError("Tailwind and daisyUI pins need a SHA-256")
        program = PinnedFile(
            "https://github.com/tailwindlabs/tailwindcss/releases/download/"
            f"v{version}/tailwindcss-{platform}",
            checksums[0],
            # Trunk looks the program up by this exact name on PATH.
            self.base / f"tailwindcss-{version}" / "tailwindcss",
            192 * 1024**2,
            0o755,
        )
        bundle = PinnedFile(
            f"https://github.com/saadeghi/daisyui/releases/download/v{bundle_version}/daisyui.mjs",
            checksums[1],
            self.base / f"daisyui-{bundle_version}" / "daisyui.mjs",
            4 * 1024**2,
            0o644,
        )
        return version, program, bundle

    @staticmethod
    def _matches(path: Path, sha256: str) -> bool:
        if path.is_symlink() or not path.is_file():
            return False
        with path.open("rb") as stream:
            return hashlib.file_digest(stream, "sha256").hexdigest() == sha256

    def install(self) -> None:
        """Publish each file under its final name only after its hash matches."""
        _, *files = self._pins()
        for file in files:
            self.fs.mkdir(file.path.parent)
            with self.fs.lock(file.path.parent / ".install.lock"):
                if not self._matches(file.path, file.sha256):
                    staging = file.path.with_name(file.path.name + ".download")
                    staging.unlink(missing_ok=True)
                    try:
                        # The program is about 109 MB. Allow a slow link five
                        # minutes per attempt; curl owns the retries.
                        self.curl.download(
                            DownloadArgs(file.url, staging, file.maximum_bytes, deadline=300)
                        )
                        if not self._matches(staging, file.sha256):
                            raise ToolingError(f"SHA-256 mismatch for {file.url}")
                        staging.replace(file.path)
                    finally:
                        staging.unlink(missing_ok=True)
                file.path.chmod(file.mode)

    def prepare(self) -> Mapping[str, str]:
        """Prove both files, place the bundle, and return Trunk's environment."""
        version, program, bundle = self._pins()
        for file in (program, bundle):
            if not self._matches(file.path, file.sha256):
                raise ToolingError(
                    f"{file.path.name} is missing or changed at {file.path}; run rv setup"
                )
        TailwindProgram(
            str(program.path), self.curl.runner, self.curl.root, self.curl.environment
        ).verify(version)
        self.fs.write_bytes(self.curl.root / BUNDLE, bundle.path.read_bytes())
        return {
            "PATH": os.pathsep.join(
                (str(program.path.parent), self.curl.environment.get("PATH", ""))
            ),
            "TRUNK_TOOLS_TAILWINDCSS": version,
        }


class TailwindProgram(ExternalTool):
    version_args = ("--help",)
