"""Promote an already published main image. No rebuilds or PAT."""
import json
import os
import re
import subprocess


def run(*args):
    return subprocess.check_output(args, text=True, stderr=subprocess.PIPE).strip()


def version(tag):
    return tuple(map(int, tag[1:].split(".")))


def next_tag(previous, subjects):
    major, minor, patch = version(previous)
    if any(re.match(r"feat(?:\([^)]+\))?!?:", line) for line in subjects):
        return f"v{major}.{minor + 1}.0"
    return f"v{major}.{minor}.{patch + 1}"


def promote(repo, sha):
    for workflow in ("ci.yml", "publish.yml"):
        result = run("gh", "run", "list", "--workflow", workflow, "--branch", "main",
                     "--event", "push", "--commit", sha, "--limit", "1",
                     "--json", "conclusion", "--jq", ".[0].conclusion")
        if result != "success":
            raise SystemExit(f"{workflow} has not passed for {sha}")

    tags = run("git", "tag", "--list", "v*").splitlines()
    previous = max((t for t in tags if re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", t)),
                   key=version)
    run("git", "merge-base", "--is-ancestor", previous, sha)
    subjects = run("git", "log", "--format=%s", f"{previous}..{sha}").splitlines()
    tag = next_tag(previous, subjects) if subjects else previous
    image = "ghcr.io/" + repo.lower()
    tools = ("docker", "buildx", "imagetools")
    # A retry after release creation repairs stable from the versioned image.
    source = f"sha-{sha}" if subjects else tag[1:]
    manifest = json.loads(run(*tools, "inspect", f"{image}:{source}",
                              "--format", "{{json .Manifest}}"))
    platforms = {(m["platform"]["os"], m["platform"]["architecture"])
                 for m in manifest["manifests"]}
    if not {("linux", "amd64"), ("linux", "arm64")} <= platforms:
        raise SystemExit("Missing release architecture")
    digest = f'{image}@{manifest["digest"]}'

    if run("gh", "api", f"repos/{repo}/commits/main", "--jq", ".sha") != sha:
        raise SystemExit("main moved, rerun on the new commit")
    if subjects:
        # An earlier run may have pushed the version before GitHub failed.
        target = f"{image}:{tag[1:]}"
        try:
            existing = run(*tools, "inspect", target, "--format", "{{.Manifest.Digest}}")
        except subprocess.CalledProcessError as error:
            if not error.stderr.strip().endswith(f"{target}: not found"):
                raise
        else:
            if existing != manifest["digest"]:
                raise SystemExit(f"{target} already points to a different build")
        run(*tools, "create", "-t", target,
            "-t", f"{image}:{tag[1:].rsplit('.', 1)[0]}", digest)
        # GitHub's workflow token does not trigger another push workflow.
        run("gh", "release", "create", tag, "--target", sha, "--generate-notes",
            "--title", f"hars {tag}", "--notes",
            "HomeKit is now included. Before upgrading an existing import, "
            f"[check the bridge pairing keys](https://github.com/{repo}/blob/{tag}/docs/INTEGRATIONS.md#homekit-bridge). "
            f"Docker: `{image}:{tag[1:]}`. "
            f"[Install this version](https://github.com/{repo}/blob/{tag}/docs/INSTALL.md#install-a-specific-version)")
    else:
        run("gh", "release", "view", tag)
    run(*tools, "create", "-t", f"{image}:stable", digest)


if __name__ == "__main__":
    promote(os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"])
