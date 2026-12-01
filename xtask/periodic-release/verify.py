"""Verify a scheduled draft from GitHub with the same verifier as tagged releases."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys


def output(*args, env=None):
    return subprocess.check_output(args, text=True, encoding="utf-8", env=env)


def main():
    tag = sys.argv[1]
    source = output("git", "rev-parse", "HEAD").strip()
    release = json.loads(output("gh", "release", "view", tag, "--json", "body,isDraft"))
    provenance = re.search(
        r"<!-- rook-periodic-build source=([0-9a-f]{40}) recipe=([0-9a-f]{40}) run=([0-9]+) -->\s*\Z",
        release["body"],
    )
    if not release["isDraft"] or not provenance or provenance[1] != source:
        raise ValueError(f"Draft {tag} has no matching scheduled build receipt")
    recipe, run_id = provenance[2], provenance[3]
    build = json.loads(output("gh", "run", "view", run_id, "--json", "headSha,name,url"))
    if build["name"] != "periodic release" or build["headSha"] != recipe:
        raise ValueError("The scheduled build receipt does not match the GitHub run")

    evidence = Path("periodic-evidence")
    evidence.mkdir()
    artifacts = Path(os.environ["RUNNER_TEMP"]) / f"rook-draft-{tag}"
    subprocess.run(["gh", "release", "download", tag, "--dir", str(artifacts)], check=True)
    runtime_env = os.environ.copy()
    for token in ("GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"):
        runtime_env.pop(token, None)
    verify = output(
        sys.executable, "xtask/probes/release-packages/verify.py", str(artifacts),
        "--host", "--skills", "skills", "--web", "web", "--version", tag.removeprefix("v"),
        "--source-commit", source, "--recipe-commit", recipe, "--run-url", build["url"], env=runtime_env,
    )
    print(verify, end="")
    (evidence / "archives.json").write_text(verify, encoding="utf-8")
    (evidence / "SHA256SUMS").write_bytes((artifacts / "SHA256SUMS").read_bytes())
    (evidence / "source.json").write_text(json.dumps({
        "tag": tag, "source": source, "recipe": recipe, "run_url": build["url"],
    }), encoding="utf-8")
    package = Path(json.loads(verify)["host_package"])
    binaries = package / "bin"
    for probe in ("credit-output", "deferred-work"):
        args = [sys.executable, f"xtask/probes/{probe}/run.py", "--bin-dir", str(binaries)]
        if probe == "credit-output":
            args += ["--output", str(evidence / "credit-output-full.json")]
        native = output(*args, env=runtime_env)
        print(native, end="")
        (evidence / f"{probe}.json").write_text(native, encoding="utf-8")
    browser = output(
        "node", "xtask/probes/web-workspace/run.mjs", "--bin-dir", str(binaries),
        "--web-dir", str(package / "share/rook/web"), env=runtime_env,
    )
    print(browser, end="")
    (evidence / "web-workspace.log").write_text(browser, encoding="utf-8")
    profile = Path(os.environ["RUNNER_TEMP"]) / "rook-release-test-profile"
    profile.mkdir()
    # Each CLI fixture creates its own configuration under its selected home.
    runtime_env.pop("ROOK_CONFIG_DIR", None)
    runtime_env.update(ROOK_HOME=str(profile), ROOK_TEST_BIN_DIR=str(binaries))
    for test in (
        "remote_agents::two_owned_daemons_exchange_agent_tasks_and_live_messages_and_keep_receipts_after_restart",
        "unicode_history_search_keeps_original_coordinates_locally_and_through_the_daemon",
        "model_call_cli::registered_secrets_are_scrubbed_in_native_compaction_requests_and_saved_prose",
        "model_call_cli::model_call_native_compaction_adds_its_own_purpose_without_rewriting_earlier_snapshots",
    ):
        native = output("cargo", "test", "--locked", "-p", "rook-cli", "--test", "cli", test, "--", "--exact", env=runtime_env)
        print(native, end="")
        (evidence / f"{test.rsplit('::', 1)[-1]}.log").write_text(native, encoding="utf-8")


if __name__ == "__main__":
    main()
