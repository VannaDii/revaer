"""Keep the compose file on the database release that the tests use."""

from .formats import yaml_document
from .workflows import mapping


def compose_findings(source: str, tested_image: str | None) -> list[str]:
    services = mapping(yaml_document(source, "compose.yaml").get("services"))
    postgres = mapping(services.get("postgres"))
    findings: list[str] = []
    if not tested_image or postgres.get("image") != tested_image:
        findings.append(
            "compose.yaml: postgres must use POSTGRES_REBASELINE_IMAGE from build-inputs.env"
        )
    if "ports" in postgres or "network_mode" in postgres:
        findings.append("compose.yaml: postgres must not be published to the host")
    return findings
