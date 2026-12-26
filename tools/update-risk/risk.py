#!/usr/bin/env python3
"""Comment on every open update pull request with how risky it is and what merging it does.

Rules only: how big the version jump is, what the component holds up, and words in the release
notes. Renovate writes one `<!-- update ... -->` line per update into the description.

A pull request that moves the VMs' `flake.lock` carries no notes: its nixpkgs commits are read for
security fixes instead. Anything that fixes a security problem gets the `security` label."""
import base64
import json
import os
import re
import urllib.request

COMMENT = "<!-- update-risk -->"
MARKER = re.compile(r"<!-- update name=(\S+) from=(\S*) to=(\S*) type=(\S*) file=(\S+) -->")

# (pattern in the name or file, points, why, what to do)
COMPONENTS = [
    (r"talos", 3, "the cluster's operating system",
     "Upgrade one node at a time with `talosctl upgrade`, and wait until etcd is healthy before the next."),
    (r"kubernetes/kubernetes", 3, "the Kubernetes control plane",
     "One minor version at a time. Check first for removed APIs. Use `talosctl upgrade-k8s`."),
    (r"cilium", 3, "all cluster networking and the service addresses",
     "Read Cilium's upgrade guide, then rerun `cilium/install.sh`."),
    (r"longhorn", 3, "every volume in the cluster", "Back up volumes first. No downgrade is supported."),
    (r"authentik", 3, "every login, including SSH and sudo",
     "Back up its database first, and go through major releases one by one. Keep the recovery path at hand."),
    (r"netbird", 3, "the way into everything private", "Keep the recovery path at hand."),
    (r"postgres|database", 3, "data", "Dump the databases first."),
    (r"mailu|stalwart", 2, "mail", "Back up the mail volumes first."),
    (r"ksbh|cert-manager", 2, "every website and certificate", "Check a site after it is applied."),
    (r"fluxcd|flux-system|forgejo|harbor|garage", 2, "what deployments depend on", "Back up its data first."),
    (r"caddy|valkey|redis", 1, "shared plumbing", ""),
]
WORDS = re.compile(
    r"breaking|migrat|manual (step|action|intervention)|action required|before upgrading|no longer|removed|deprecat|irreversible",
    re.IGNORECASE,
)


LOCK = "proxmox/flake.lock"
SECURITY_COMMENT = "<!-- update-security -->"
SECURITY = re.compile(r"CVE-\d{4}-\d+|GHSA(-[0-9a-z]{4}){3}|\bsecurity\b", re.IGNORECASE)
# nixpkgs names of what the VMs run and are exposed through.
WATCHED = re.compile(
    r"(linux(_[0-9_]+)?|openssh|openssl|sudo|systemd|glibc|curl|sssd|nftables|unbound|dnsmasq|kea|"
    r"wireguard-tools|netbird|podman|docker|nginx|caddy|postgresql(_\d+)?|nfs-utils|crowdsec|git|python3)"
)


def fix(commit):
    """A nixpkgs commit as (watched, id, title) if it is a security fix, else None. A new stable
    kernel counts even without a CVE number: kernel fixes rarely name one."""
    if len(commit.get("parents", [])) > 1:
        return None
    message = commit["commit"]["message"]
    title = re.sub(r"^\[[^\]]*\]\s*", "", message.splitlines()[0])
    package = title.split(":")[0].strip()
    watched = bool(WATCHED.fullmatch(package))
    kernel = watched and package.startswith("linux") and "->" in title
    if not (kernel or SECURITY.search(message)):
        return None
    ids = sorted({found.group(0).upper() for found in re.finditer(r"CVE-\d{4}-\d+", message, re.IGNORECASE)})
    # A zero-width space keeps quoted @names from notifying anyone.
    text = title.replace("@", "@" + chr(0x200b))[:200]
    return watched, commit["sha"][:12], f"{text} ({', '.join(ids[:5])})" if ids else text


def security_report(fixes, old, new, complete):
    watched = [f"- `{sha}` {text}" for important, sha, text in fixes if important]
    others = [f"- `{sha}` {text}" for important, sha, text in fixes if not important]
    head = f"## Security: {len(watched)} fixes in what your VMs run" if watched else "## Security: nothing urgent"
    parts = [SECURITY_COMMENT, head, "", f"nixpkgs `{old[:12]}` → `{new[:12]}`.", ""]
    parts += [*watched, ""] if watched else []
    if others:
        parts += [f"<details><summary>{len(others)} security fixes in other packages</summary>", "", *others[:100], "", "</details>", ""]
    if not complete:
        parts += ["**Too many commits to read them all**: treat this one as urgent.", ""]
    parts.append("Merging changes nothing running: merge, then `infra update <vm>...` for the VMs.")
    return "\n".join(parts)


def nixpkgs_commits(old, new):
    """The commits between two revisions, and whether that is all of them."""
    commits = []
    for page in range(1, 41):
        request = urllib.request.Request(
            f"https://api.github.com/repos/NixOS/nixpkgs/compare/{old}...{new}?per_page=100&page={page}",
            headers={"Accept": "application/vnd.github+json", "User-Agent": "update-risk"},
        )
        if token := os.environ.get("GH_TOKEN"):
            request.add_header("Authorization", f"Bearer {token}")
        with urllib.request.urlopen(request, timeout=60) as response:
            answer = json.load(response)
        commits += answer["commits"]
        if not answer["commits"] or len(commits) >= answer["total_commits"]:
            return commits, True
    return commits, False


def jump(old, new, kind):
    """Points and words for the size of the version change."""
    if kind in ("digest", "pin", "pinDigest"):
        return 0, "same version, new build"
    if kind == "major":
        return 3, "major version"
    if kind == "minor":
        if old.lstrip("v").startswith("0."):
            return 2, "minor version before 1.0, which may break things"
        return 1, "minor version"
    if kind == "patch":
        return 0, "patch version"
    return 1, f"{kind or 'unknown'} change"


def release_notes(body):
    """Only the upstream notes: Renovate's own text says "rebase" and "merge", not what changed."""
    found = re.search(r"^### Release Notes$(.*?)(?=^### Configuration$|\Z)", body, re.MULTILINE | re.DOTALL)
    return found.group(1) if found else ""


def effect(file):
    if file.startswith("flux/"):
        return "Merging **deploys it**: Flux applies it within about ten minutes."
    if file.endswith(".tfvars.example"):
        return ("Merging changes nothing running: copy the version into `proxmox/infrastructure.tfvars`, "
                "then `infra prod switch <vm>`.")
    if file.startswith("proxmox/vms/talos/"):
        return "Merging changes nothing running: it is applied to the cluster by hand."
    return "Merging changes nothing running: it takes effect at the next build."


def assess(body):
    """Return the level and the comment for a pull request description, or None without markers."""
    updates = list(dict.fromkeys(MARKER.findall(body)))
    if not updates:
        return None
    notes = release_notes(body)
    flagged = [line.strip() for line in notes.splitlines() if WORDS.search(line)]
    worst, rows, advice, effects = 0, [], [], []
    for name, old, new, kind, file in updates:
        points, size = jump(old, new, kind)
        reasons = [size]
        for pattern, weight, why, what in COMPONENTS:
            if re.search(pattern, f"{name} {file.removeprefix('flux/')}", re.IGNORECASE):
                points += weight
                reasons.append(why)
                if what and f"- {what}" not in advice:
                    advice.append(f"- {what}")
                break
        worst = max(worst, points)
        rows.append(f"| `{name}` | `{old}` → `{new}` | {'; '.join(reasons)} |")
        if effect(file) not in effects:
            effects.append(effect(file))
    if flagged:
        worst += 2
    level = "HIGH" if worst >= 4 else "MEDIUM" if worst >= 2 else "LOW"

    parts = [COMMENT, f"## Risk: {level}", "", "| Update | Version | Why |", "|---|---|---|", *rows, ""]
    parts += ["### Merging", *[f"- {line}" for line in effects], ""]
    if advice:
        parts += ["### Before and after", *advice, ""]
    if flagged:
        # A zero-width space keeps quoted @names from notifying anyone.
        quoted = [f"> {line.replace('@', '@' + chr(0x200b))[:300]}" for line in flagged[:15]]
        parts += [f"### Lines in the release notes to read ({len(flagged)})", "\n>\n".join(quoted), ""]
    elif notes:
        parts += ["The release notes below mention nothing about breaking changes or migrations.", ""]
    else:
        parts += ["**No release notes were found.** Read them upstream before merging.", ""]
    parts.append("Undo: revert the merge. This does not undo a database or storage migration.")
    return level, "\n".join(parts)


def api(path, method="GET", data=None):
    request = urllib.request.Request(
        f"{os.environ['SERVER_URL']}/api/v1/repos/{os.environ['REPOSITORY']}{path}",
        method=method,
        data=None if data is None else json.dumps(data).encode(),
        headers={"Authorization": f"token {os.environ['TOKEN']}", "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def revision(ref):
    content = api(f"/contents/{LOCK}?ref={ref}")["content"]
    nodes = json.loads(base64.b64decode(content))["nodes"]
    return nodes[nodes["root"]["inputs"]["nixpkgs"]]["locked"]["rev"]


def label_security(number):
    labels = api("/labels?limit=50")
    label = next((l for l in labels if l["name"] == "security"), None)
    label = label or api("/labels", "POST", {"name": "security", "color": "#d73a4a"})
    api(f"/issues/{number}/labels", "POST", {"labels": [label["id"]]})


def check_lock(pull):
    """Report the security fixes a new nixpkgs brings. A new comment, which notifies, only when
    there is a watched fix that no earlier one named."""
    old, new = revision(pull["base"]["ref"]), revision(pull["head"]["sha"])
    if old == new:
        return
    commits, complete = nixpkgs_commits(old, new)
    fixes = [found for commit in commits if (found := fix(commit))]
    urgent = [sha for important, sha, _ in fixes if important]
    number = pull["number"]
    said = "".join(c["body"] for c in api(f"/issues/{number}/comments") if c["body"].startswith(SECURITY_COMMENT))
    if urgent or not complete:
        label_security(number)
    if not said or any(sha not in said for sha in urgent):
        api(f"/issues/{number}/comments", "POST", {"body": security_report(fixes, old, new, complete)})
    print(f"#{number}: {len(urgent)} watched security fixes")


def main():
    page = 1
    while pulls := api(f"/pulls?state=open&limit=50&page={page}"):
        page += 1
        for pull in pulls:
            if any(f["filename"] == LOCK for f in api(f"/pulls/{pull['number']}/files")):
                check_lock(pull)
                continue
            result = assess(pull["body"] or "")
            if result is None:
                continue
            level, text = result
            number = pull["number"]
            if SECURITY.search(release_notes(pull["body"])):
                label_security(number)
            old = next((c for c in api(f"/issues/{number}/comments") if c["body"].startswith(COMMENT)), None)
            if old is None:
                api(f"/issues/{number}/comments", "POST", {"body": text})
            elif old["body"] != text:
                api(f"/issues/comments/{old['id']}", "PATCH", {"body": text})
            print(f"#{number}: {level}")


if __name__ == "__main__":
    main()
