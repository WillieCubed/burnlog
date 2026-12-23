"""Canonical org/product/repo manifest loading and path normalization."""

import re
import tomllib

from .common import expand_home


class Manifest:
    def __init__(self, path):
        with open(path, "rb") as handle:
            raw = tomllib.load(handle)
        self.raw = raw
        self.org_labels = {k: v.get("label", k) for k, v in raw.get("orgs", {}).items()}
        self.remotes = {}
        self.paths = []
        self.names = {}
        for entry in raw.get("repos", []):
            target = (entry["org"], entry["product"], entry["repo"])
            for remote in entry.get("remotes", []):
                self.remotes[remote.lower().strip()] = target
            for p in entry.get("paths", []):
                self.paths.append((expand_home(p).lower().rstrip("/"), target))
            for name in entry.get("names", []):
                self.names[name.lower().strip()] = target
        self.paths.sort(key=lambda item: -len(item[0]))

        self.umbrellas = [
            (
                expand_home(u["path"]).lower().rstrip("/"),
                u["org"],
                u.get("default_product"),
                u.get("default_repo"),
            )
            for u in raw.get("umbrella", {}).get("paths", [])
        ]
        self.umbrellas.sort(key=lambda item: -len(item[0]))

        disc = raw.get("discovery") or {}
        self.org_dirs = [expand_home(p).rstrip("/") for p in disc.get("org_dirs", [])]
        self.worktree_roots = [
            expand_home(p).rstrip("/")
            for p in disc.get("worktree_roots", ["~/.codex/worktrees", "~/.gemini/antigravity/worktrees"])
        ]
        self.extra_path_prefixes = [expand_home(p).rstrip("/") for p in disc.get("extra_path_prefixes", [])]
        self.path_rules = [
            (r["contains"].lower(), (r["org"], r["product"], r["repo"]))
            for r in raw.get("path_rules", [])
        ]
        self.discovered_remotes = {}

    def meta_collector_config(self):
        return {
            "umbrella_paths": [u[0] for u in self.umbrellas],
            "org_dirs": self.org_dirs,
            "worktree_roots": self.worktree_roots,
            "extra_path_prefixes": self.extra_path_prefixes,
        }

    def add_discovered_remotes(self, remotes_map):
        for path, remote in (remotes_map or {}).items():
            self.discovered_remotes[path.lower().rstrip("/")] = remote.lower().strip()

    def _strip_worktree_repo_name(self, low_path):
        for wt_root in sorted(self.worktree_roots, key=len, reverse=True):
            wlow = wt_root.lower()
            if not low_path.startswith(wlow + "/"):
                continue
            rest = low_path[len(wlow) + 1:].split("/")
            if wlow.endswith("/.codex/worktrees"):
                return rest[1] if len(rest) >= 2 else rest[0]
            return re.sub(r"-\d{6,}$", "", rest[0])
        return None

    def match_remote(self, remote):
        if not remote:
            return None
        cleaned = re.sub(r"\.git$", "", remote.lower().strip())
        if "://" in cleaned or cleaned.startswith("git@"):
            match = re.search(r"[:/]([^/:]+/[^/]+)$", cleaned)
            if match:
                cleaned = match.group(1)
        return self.remotes.get(cleaned)

    def match_umbrella(self, path):
        if not path:
            return None
        low = path.lower().rstrip("/")
        for upath, uorg, dprod, drepo in self.umbrellas:
            if low == upath:
                return (uorg, dprod, drepo)
        return None

    def decode_claude_project_dir(self, proj_dir):
        if not proj_dir:
            return None
        candidates = (
            {u[0] for u in self.umbrellas}
            | set(self.org_dirs)
            | set(self.worktree_roots)
            | set(self.extra_path_prefixes)
            | {p for p, _ in self.paths}
        )
        encoded = sorted(
            ((re.sub(r"[^A-Za-z0-9]", "-", c).lower(), c) for c in candidates if c),
            key=lambda item: -len(item[0]),
        )
        low = proj_dir.lower()
        for enc, real in encoded:
            if low == enc:
                return real
            if low.startswith(enc + "-"):
                return real.rstrip("/") + "/" + proj_dir[len(enc) + 1:]
        return proj_dir

    def resolve_path(self, path):
        """Return (org, product, repo) or None for unmapped or umbrella root paths."""
        if not path:
            return None
        cleaned = path[7:].replace("%20", " ") if path.startswith("file://") else path
        low = cleaned.lower().rstrip("/")
        if self.match_umbrella(low):
            return None

        for rpath, remote in self.discovered_remotes.items():
            if low == rpath or low.startswith(rpath + "/"):
                hit = self.match_remote(remote)
                if hit:
                    return hit

        for prefix, target in self.paths:
            if low == prefix or low.startswith(prefix + "/"):
                return target
            if prefix.endswith("-") and low.startswith(prefix):
                return target

        wt_name = self._strip_worktree_repo_name(low)
        if wt_name:
            wlow = wt_name.lower()
            hit = self.names.get(wlow)
            if hit:
                return hit
            for key in sorted(self.names.keys(), key=len, reverse=True):
                if wlow.startswith(key + "-"):
                    return self.names[key]

        for needle, target in self.path_rules:
            if needle in low:
                return target
        return None
