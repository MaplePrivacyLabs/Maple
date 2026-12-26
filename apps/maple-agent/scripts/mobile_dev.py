"""The release profile shared by both native Work Dev clients."""
import json
from pathlib import Path


WORK = Path(__file__).resolve().parents[1]
DEV = json.loads((WORK / "release-profiles.json").read_text())["dev"]
BUNDLE = "cloud.opensecret.maple.agent.dev"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def check_runtime(metadata, source):
    require(DEV["bundle_id"] == BUNDLE and DEV["pcr_environment"] == "development", "Wrong Dev profile")
    runtime = {k: DEV[k] for k in (
        "bundle_id", "api_url", "billing_api_url", "web_url", "client_id", "pcr_environment", "auth_origin",
    )}
    runtime.update(lane="dev", source_sha=source, relay="https://relay-dev.maple.ai/")
    require(metadata == runtime, "Unexpected Rust profile or source revision")
