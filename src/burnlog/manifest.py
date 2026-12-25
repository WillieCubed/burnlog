"""Canonical org/product/repo manifest loading and cross-host path normalization."""

import os
import re
import tomllib
from collections import defaultdict

from .common import HOME, expand_home, normalize_home_tilde


class Manifest:
    def __init__(self, path):
        with open(path, "rb") as handle:
            raw = tomllib.load(handle)
        self.raw = raw
        self.org_labels = {k: v.get("label", k) for k, v in raw.get("orgs", {}).items()}
        self.remotes = {}
        self.paths = []
        self.names = {}
        basename_targets = defaultdict(set)
        for entry in raw.get("repos", []):
            target = (entry["org"], entry["product"], entry["repo"])
            repo_base = entry["repo"].lower().strip().rstrip("/")
            if repo_base:
                basename_targets[repo_base].add(target)
            for remote in entry.get("remotes", []):
                self.remotes[remote.lower().strip()] = target
            for p in entry.get("paths", []):
                canon = normalize_home_tilde(p, HOME).lower()
                if canon not in ("/", "~"):
                    canon = canon.rstrip("/")
                self.paths.append((canon, target))
                pbase = os.path.basename(canon.rstrip("/"))
                if pbase:
                    basename_targets[pbase].add(target)
            for name in entry.get("names", []):
                nlow = name.lower().strip()
                self.names[nlow] = target
                basename_targets[nlow].add(target)
        self.paths.sort(key=lambda item: -len(item[0]))
        self.ambiguous_repo_names = sorted(
            name for name, targets in basename_targets.items() if len(targets) > 1
        )

        self.umbrellas = []
        for u in raw.get("umbrella", {}).get("paths", []):
            canon = normalize_home_tilde(u["path"], HOME)
            self.umbrellas.append((canon, canon.lower(), u["org"], u.get("default_product"), u.get("default_repo")))
        self.umbrellas.sort(key=lambda item: -len(item[1]))

        disc = raw.get("discovery") or {}
        self.org_dirs = [normalize_home_tilde(p, HOME) for p in disc.get("org_dirs", [])]
        self.worktree_roots = [
            normalize_home_tilde(p, HOME)
            for p in disc.get("worktree_roots", ["~/.codex/worktrees", "~/.gemini/antigravity/worktrees"])
        ]
        self.extra_path_prefixes = [normalize_home_tilde(p, HOME) for p in disc.get("extra_path_prefixes", [])]
        self.path_rules = [
            (r["contains"].replace("\\", "/").lower(), (r["org"], r["product"], r["repo"]))
            for r in raw.get("path_rules", [])
        ]
        self.discovered_remotes = {}

    def meta_collector_config(self):
        return {
            "umbrella_paths": [u[0] for u in self.umbrellas],
            "org_dirs": list(self.org_dirs),
            "worktree_roots": list(self.worktree_roots),
            "extra_path_prefixes": list(self.extra_path_prefixes),
            "ambiguous_repo_names": list(self.ambiguous_repo_names),
        }

    def add_discovered_remotes(self, remotes_map, host_home=None):
        for path, remote in (remotes_map or {}).items():
            canon = normalize_home_tilde(path, host_home).lower()
            if canon not in ("/", "~"):
                canon = canon.rstrip("/")
            self.discovered_remotes[canon] = remote.lower().strip()

    def _strip_worktree_repo_name(self, low_path):
        for wt_root in sorted(self.worktree_roots, key=len, reverse=True):
            wlow = wt_root.lower().rstrip("/")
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

    def match_umbrella(self, path, host_home=None):
        if not path:
            return None
        low = normalize_home_tilde(path, host_home).lower()
        if low not in ("/", "~"):
            low = low.rstrip("/")
        for _raw, ulow, uorg, dprod, drepo in self.umbrellas:
            if low == ulow:
                return (uorg, dprod, drepo)
        return None

    def decode_claude_project_dir(self, proj_dir, host_home=None):
        if not proj_dir:
            return None
        candidates = (
            {u[0] for u in self.umbrellas}
            | set(self.org_dirs)
            | set(self.worktree_roots)
            | set(self.extra_path_prefixes)
            | {p for p, _ in self.paths}
        )
        homes = []
        for h in (host_home, HOME):
            if h and h not in homes:
                homes.append(h)

        pairs = []
        for cand in candidates:
            if not cand:
                continue
            if cand == "~" or cand.startswith("~/"):
                for h in homes:
                    expanded = expand_home(cand, h)
                    pairs.append((re.sub(r"[^A-Za-z0-9]", "-", expanded).lower(), cand))
            else:
                pairs.append((re.sub(r"[^A-Za-z0-9]", "-", cand).lower(), cand))
        pairs.sort(key=lambda item: -len(item[0]))
        low = proj_dir.lower()
        for enc, canon in pairs:
            if low == enc:
                return canon
            if low.startswith(enc + "-"):
                return canon.rstrip("/") + "/" + proj_dir[len(enc) + 1:]
        return proj_dir

    def resolve_path(self, path, host_home=None):
        """Return (org, product, repo) or None for unmapped or umbrella root paths."""
        if not path:
            return None
        canon = normalize_home_tilde(path, host_home)
        low = canon.lower()
        if low not in ("/", "~"):
            low = low.rstrip("/")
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
