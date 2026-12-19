"""Hit ranking — turns raw scanner output into results worth reading.

Scanners report "found" whenever a profile URL answers like an existing page.
Two things make that untrustworthy: soft-404 sites answer HTTP 200 for ANY
username, and two tools report the same profile twice under different labels
("Hugging Face" vs "HuggingFace"). build_hits() merges a job's per-tool found
lists by canonical URL and tiers every hit so consumers can rank, not guess.
"""

from __future__ import annotations

import json
import os
import re
from pathlib import Path

SOFT_FILE = Path(__file__).resolve().parent.parent / "data" / "soft_sites.json"
CALIBRATE_TTL = int(os.environ.get("OSINT_SOFT_TTL", str(6 * 3600)))

# Hosts that answered "found" for random control usernames — measured
# 2026-12-19 (4 sherlock runs, 3 maigret runs). calibrate.run() re-measures and
# merges into data/soft_sites.json, so the set follows platform drift.
SOFT_HOSTS_SEED = frozenset(
    {
        "7cups.com",
        "forums.envato.com",
        "tiktok.com",
        "f3.cool",
        "pychess.org",
        "kongregate.com",
        "pling.com",
        "championat.com",
        "chaturbate.com",
        "spatial.io",
        "aniworld.to",
        "memrise.com",
        "filmweb.pl",
        "fixya.com",
        "polymarket.com",
    }
)

# "Found" is unreliable by design: login wall, or a generic 200 regardless of
# profile existence (notes mirror grading.PLATFORM_BEHAVIOR).
UNRELIABLE_HOSTS = frozenset(
    {
        "facebook.com",
        "instagram.com",
        "twitter.com",
        "x.com",
        "medium.com",
        "deviantart.com",
        "steam.com",
        "steamcommunity.com",
        "pinterest.com",
    }
)

# Missing profiles are reliably distinguishable: verified for the lite edge
# engine (functions/api/[[path]].js SITES) and never seen in a control probe.
STRICT_HOSTS = frozenset(
    {
        "github.com",
        "gitlab.com",
        "codeberg.org",
        "bitbucket.org",
        "sourceforge.net",
        "hub.docker.com",
        "rubygems.org",
        "huggingface.co",
        "news.ycombinator.com",
        "youtube.com",
        "dev.to",
        "behance.net",
        "dribbble.com",
        "flickr.com",
        "vimeo.com",
        "soundcloud.com",
        "tumblr.com",
        "t.me",
        "telegram.me",
        "mastodon.social",
        "substack.com",
        "linktr.ee",
        "patreon.com",
        "gumroad.com",
        "replit.com",
        "hackerrank.com",
        "codewars.com",
        "wikipedia.org",
        "keybase.io",
        "chess.com",
        "lichess.org",
        "9gag.com",
        "letterboxd.com",
        "redbubble.com",
        "speakerdeck.com",
        "goodreads.com",
        "disqus.com",
        "openstreetmap.org",
        "reddit.com",
        "bsky.app",
        "about.me",
        "api.mojang.com",
    }
)

TIERS = ("verified", "likely", "single", "weak", "filtered")
SCORE = {"verified": 90, "likely": 70, "single": 50, "weak": 25, "filtered": 0}


def host_of(url: str | None) -> str:
    """Lowercase host without a leading www. ('' when there is no URL)."""
    if not url:
        return ""
    rest = url.split("://", 1)[-1]
    if "@" in rest.split("/", 1)[0]:
        rest = rest.split("@", 1)[1]
    host = rest.split("/", 1)[0].split("?", 1)[0].split("#", 1)[0].split(":", 1)[0]
    host = host.lower()
    return host[4:] if host.startswith("www.") else host


def canon(url: str) -> str:
    """Merge key for one profile across tools: host + path, no scheme/query/slash."""
    rest = url.split("://", 1)[-1]
    rest = rest.split("?", 1)[0].split("#", 1)[0].rstrip("/")
    return rest.lower()


_SECOND_LEVEL = {  # public-suffix style second labels: {name}.co.uk is one domain
    "co", "com", "org", "net", "gov", "ac", "edu", "or", "ne", "go", "gob", "mil",
}


def reg_domain(host: str) -> str:
    """Platform identity of a host: github.com, forums.envato.com → envato.com."""
    parts = host.split(".")
    if len(parts) <= 2:
        return host
    if parts[-2] in _SECOND_LEVEL and len(parts[-1]) == 2:
        return ".".join(parts[-3:])
    return ".".join(parts[-2:])


def profile_key(url: str, handle: str | None) -> str:
    """(platform, handle) when the URL carries the scanned handle as a path
    segment or subdomain label — so github.com/x, www.github.com/x and
    youtube.com/@x/about all merge. Falls back to the canonical URL."""
    host = host_of(url)
    if not handle:
        return canon(url)
    h = handle.strip().lower()
    after_host = url.split("://", 1)[-1].split("/", 1)
    segs = [s.lower() for s in after_host[1].split("?")[0].split("#")[0].split("/")] if len(after_host) > 1 else []
    if h in segs or f"@{h}" in segs or h in host.split("."):
        return f"{reg_domain(host)}/{h}"
    return canon(url)


def _matches(host: str, keys: frozenset[str] | set[str]) -> bool:
    return any(host == k or host.endswith("." + k) for k in keys)


def _load_runs() -> list[dict]:
    try:
        runs = json.loads(SOFT_FILE.read_text()).get("runs", [])
        return runs if isinstance(runs, list) else []
    except (OSError, ValueError):
        return []


def soft_hosts() -> frozenset[str]:
    """Seed ∪ hosts flagged by any of the last four control runs.

    A host stays soft once flagged: one control run that happens to miss it
    (slow site, timeout) must not readmit its false positives. A site that
    really was fixed ages out after four clean rounds (~a day at the 6h TTL).
    """
    hosts: set[str] = set(SOFT_HOSTS_SEED)
    for run in _load_runs()[-4:]:
        for tool_hosts in (run.get("hosts") or {}).values():
            hosts.update(tool_hosts)
    return frozenset(hosts)


def classify(host: str, site: str | None, tools: int, soft: frozenset[str]) -> tuple[str, str]:
    """→ (tier, reason). Order matters: a login wall beats corroboration."""
    label = (site or "").lower()
    if (host and _matches(host, soft)) or (not host and label in soft):
        return "filtered", "answers 200 for any username (control probe)"
    if _matches(host, UNRELIABLE_HOSTS):
        return "weak", "platform answers 200 or a login wall for missing profiles"
    if tools >= 2:
        return "verified", f"confirmed by {tools} tools"
    if _matches(host, STRICT_HOSTS):
        return "likely", "reliable platform, single tool"
    return "single", "single tool, unverified platform"


def build_hits(results: list[dict], job_qtype: str = "") -> list[dict]:
    """Merge per-tool found lists into ranked hits; annotate the items in place.

    Hits carry their subject (qtype, qvalue) so a multi-subject Case File job
    stays separable downstream (nexus ingests each subject on its own entity).
    """
    soft = soft_hosts()
    groups: dict[str, dict] = {}
    for res in results:
        if res.get("status") != "done":
            continue
        tool = res.get("tool", "?")
        qtype = res.get("qtype") or job_qtype
        handle = res.get("qvalue")
        for item in res.get("found", []):
            url = item.get("url")
            if url:
                host = host_of(url)
                key = profile_key(url, handle)
            else:
                host = ""
                key = f"nourl:{str(item.get('site', '')).strip().lower()}"
            key = f"{qtype}|{handle}|{key}"
            g = groups.setdefault(
                key,
                {
                    "qtype": qtype,
                    "qvalue": handle,
                    "site": item.get("site"),
                    "url": url,
                    "host": host,
                    "platform": reg_domain(host) if host else "",
                    "handle": handle if url else None,
                    "tools": [],
                    "_items": [],
                },
            )
            if tool not in g["tools"]:
                g["tools"].append(tool)
            g["_items"].append(item)

    hits = []
    for g in groups.values():
        tier, reason = classify(g["host"], g["site"], len(g["tools"]), soft)
        hit = {
            "qtype": g["qtype"],
            "qvalue": g["qvalue"],
            "site": g["site"],
            "url": g["url"],
            "host": g["host"],
            "platform": g["platform"],
            "handle": g["handle"],
            "tools": g["tools"],
            "tier": tier,
            "score": SCORE[tier],
            "soft": tier == "filtered",
            "reason": reason,
        }
        hits.append(hit)
        for item in g["_items"]:
            item.update(
                tier=tier,
                score=hit["score"],
                soft=hit["soft"],
                host=g["host"],
                platform=g["platform"],
                tools=g["tools"],
                corroborated=len(g["tools"]) >= 2,
            )
    hits.sort(key=lambda h: (-h["score"], h["host"]))
    return hits


def tier_counts(hits: list[dict]) -> dict[str, int]:
    counts = {t: 0 for t in TIERS}
    for h in hits:
        counts[h["tier"]] = counts.get(h["tier"], 0) + 1
    return counts


def summary_line(hits: list[dict]) -> str:
    counts = tier_counts(hits)
    parts = [
        f"{counts[t]} {label}" for t, label in TIER_LABELS.items() if counts.get(t)
    ]
    return " · ".join(parts) if parts else "no hits"


TIER_LABELS = {
    "verified": "verified",
    "likely": "likely",
    "single": "single-source",
    "weak": "unreliable",
    "filtered": "filtered (soft-404)",
}


# ── page check ──────────────────────────────────────────────────────────────
# Two tools agreeing is not verification: they share site lists, and a profile
# may have been deleted since. After a scan closes the hub fetches the top hit
# URLs itself and records what each page says.

VERIFY_UA = (
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) "
    "Chrome/126.0 Safari/537.36"
)
VERIFY_TIMEOUT = float(os.environ.get("OSINT_VERIFY_TIMEOUT", "10"))
VERIFY_MAX = int(os.environ.get("OSINT_VERIFY_MAX", "60"))
VERIFY_WORKERS = int(os.environ.get("OSINT_VERIFY_WORKERS", "8"))

_TITLE_RE = re.compile(r"<title[^>]*>(.*?)</title>", re.I | re.S)


def check_page(url: str, handle: str) -> dict:
    """What the profile page itself says.

    confirmed — 200 and the handle is on the page (title, body or final URL)
    up        — 200 but the handle is not in the HTML (JS-rendered page)
    gone      — 404 / 410: removed, or the tool's claim was wrong
    blocked   — anything else (login wall, anti-bot, 5xx)
    """
    try:
        import httpx

        with httpx.Client(
            timeout=VERIFY_TIMEOUT,
            follow_redirects=True,
            headers={"User-Agent": VERIFY_UA, "Accept-Language": "en"},
        ) as client:
            r = client.get(url)
    except Exception as exc:  # noqa: BLE001 — a unreachable page is a result too
        return {"state": "error", "error": type(exc).__name__}
    code = r.status_code
    if code in (404, 410):
        return {"state": "gone", "status": code}
    if code != 200:
        return {"state": "blocked", "status": code}
    text = r.text[:200_000]
    m = _TITLE_RE.search(text)
    title = " ".join(m.group(1).split())[:120] if m else ""
    needle = handle.lower()
    on_page = needle in text.lower() or needle in title.lower() or needle in str(r.url).lower()
    return {"state": "confirmed" if on_page else "up", "status": code, "title": title}


def verify_hits(job) -> dict:
    """Fetch the top hits' pages and record the verdict on each hit.

    A page that is gone is demoted to `weak` — shown, not counted. The job's
    hit list and result rows are swapped atomically (new objects, replaced
    under the job lock) so a snapshot taken mid-check never serialises a
    half-updated row.
    """
    todo = [
        h
        for h in job.hits
        if not h.get("soft") and str(h.get("url") or "").startswith("http")
    ][:VERIFY_MAX]
    states: dict[int, dict] = {}
    if todo:
        from concurrent.futures import ThreadPoolExecutor

        with ThreadPoolExecutor(max_workers=VERIFY_WORKERS) as ex:
            for h, res in zip(
                todo,
                ex.map(lambda h: check_page(h["url"], str(h.get("handle") or h.get("qvalue") or "").lower()), todo),
            ):
                states[id(h)] = res

    new_hits = []
    for h in job.hits:
        h2 = dict(h)
        res = states.get(id(h))
        if res:
            h2["check"] = res
            if res["state"] == "gone":
                h2["tier"] = "weak"
                h2["score"] = 15
                h2["reason"] = f"page is gone ({res['status']}) — removed, or a tool false positive"
        new_hits.append(h2)
    new_hits.sort(key=lambda h: (-h.get("score", 0), h.get("host", "")))
    by_url = {(h.get("url"), h.get("site")): h for h in new_hits if h.get("check")}

    new_results = []
    for r in job.results:
        r2 = dict(r)
        found = []
        for item in r.get("found", []):
            i2 = dict(item)
            hit = by_url.get((item.get("url"), item.get("site")))
            if hit:
                i2.update(tier=hit["tier"], score=hit["score"], reason=hit["reason"], check=hit["check"])
            found.append(i2)
        r2["found"] = found
        new_results.append(r2)

    counts: dict[str, int] = {}
    for res in states.values():
        counts[res["state"]] = counts.get(res["state"], 0) + 1
    out = {"state": "done", "checked": len(todo), **counts}
    with job.lock:
        job.hits = new_hits
        job.results = new_results
        job.verify = out
    if counts.get("gone"):
        job.emit(
            "log",
            tool="hub",
            qtype=None,
            line=f"[hub] page check: {counts['gone']} hit(s) are gone (404) — demoted, shown but not counted",
        )
    job.emit("hits_verified", **out)
    return out
