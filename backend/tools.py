"""Scanner tool registry for Qalarc OSINT Hub.

Each tool defines: availability resolution, command builder, and an output-line
parser. CLI flags drift between tool versions — verify with `<tool> --help`
after installs and adjust build() functions here (this file is the source of
truth for scanner integration).
"""

from __future__ import annotations

import os
import re
import shutil
import sys
from pathlib import Path
from typing import Callable, Optional

BASE_DIR = Path(__file__).resolve().parent
VENV_BIN = BASE_DIR / ".venv" / "bin"  # NB: do NOT use sys.executable.resolve()
# (venv python is a symlink to system python; resolving it loses the venv bin dir)
PROJECT_DIR = BASE_DIR.parent
BIN_DIR = BASE_DIR / "bin"  # local binaries (phoneinfoga)
PUBLIC_REPOS = PROJECT_DIR.parent / "public_repos"  # cloned catalog (searchphone)

ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
URL_RE = re.compile(r"https?://[^\s\"')\]]+")

DATING_DOMAINS = {
    "tinder.com",
    "badoo.com",
    "meetme.com",
    "adultfriendfinder.com",
    "okcupid.com",
    "pof.com",
    "match.com",
    "hinge.co",
    "bumble.com",
    "grindr.com",
    "feeld.co",
    "zoosk.com",
    "ashleymadison.com",
    "eharmony.com",
}


def strip_ansi(s: str) -> str:
    return ANSI_RE.sub("", s)


def resolve_exe(name: str) -> Optional[Path]:
    """Find an executable: venv bin → backend/bin → PATH."""
    for d in (VENV_BIN, BIN_DIR):
        p = d / name
        if p.is_file() and os.access(p, os.X_OK):
            return p
    found = shutil.which(name)
    return Path(found) if found else None


def parse_plus_line(line: str, require_url: bool = True) -> Optional[dict]:
    """Parse `[+] Site: https://url` style lines (sherlock/maigret/ignorant).

    require_url=True  → only lines containing a URL count as found (sherlock/maigret —
                        avoids maigret's banner lines like '[+] Using sites database')
    require_url=False → also accepts '[+] Site : note' (ignorant's phone-registered hits)

    Handles variants:
      [+] GitHub: https://github.com/john
      [+] tinder.com (Tinder): https://tinder.com/@john (200)
      [+] snapchat : Phone number found          (ignorant, no URL)
    """
    line = strip_ansi(line)
    if "[+]" not in line:
        return None
    text = line.split("[+]", 1)[1].strip()
    m = URL_RE.search(text)
    if m:
        url = m.group(0).rstrip(".,);")
        head = text[: m.start()].strip(" :-(").strip()
        head = re.sub(r"\s*\([^)]*\)\s*$", "", head).strip()  # drop trailing "(domain)"
        return {"site": head or url, "url": url}
    if require_url:
        return None
    txt = text.rstrip(".")
    if "[-]" in txt or "[x]" in txt or "not used" in txt.lower():
        return (
            None  # legend/summary lines, e.g. "[+] used, [-] not used, [x] rate limit"
        )
    if ":" in txt:
        txt = txt.split(":", 1)[0].strip()
    txt = txt.strip("()").strip()
    return {"site": txt, "url": None} if txt else None


# --- phoneinfoga structured-info parser -------------------------------------
# v3 scan output shape:
#   Results for googlesearch
#     Social media:            <- subsection headers end with ':' (skipped)
#     URL: https://...         <- Google-dork pivots -> info items
#   Results for local
#     Raw local: 0425228338    <- key: value pairs -> info items
#     Country: AU
PIG_INFO_KEYS = {
    "raw local",
    "local",
    "e164",
    "international",
    "country",
    "carrier",
    "line type",
    "number type",
    "region",
    "timezone",
    "valid",
    "type",
    "area",
}


def parse_phoneinfoga_info(line: str) -> Optional[dict]:
    line = strip_ansi(line).strip()
    if line.lower().startswith("url:"):
        url = line.split(":", 1)[1].strip()
        if url.startswith("http"):
            return {"key": "search pivot", "url": url}
        return None
    if ":" in line and not line.endswith(":"):
        k, v = line.split(":", 1)
        k, v = k.strip(), v.strip()
        if k.lower() in PIG_INFO_KEYS and v:
            return {"key": k, "value": v}
    return None


def _holehe(value: str, opts: dict):
    # through the runner: the console script asks pypi.org for a newer version
    # on every run and installs it in place (see runners/holehe_noupdate.py).
    # `quiet` (NEXUS always asks for it) drops the checks that can reach the
    # address's owner — password-recovery requests and a Discord sign-up attempt
    cmd = [
        str(VENV_BIN / "python"),
        str(BASE_DIR / "runners" / "holehe_noupdate.py"),
        value,
        "--no-color",
        "--no-clear",
    ]
    if opts.get("quiet"):
        cmd.append("--quiet")
    return cmd, None


def _revimg(value: str, opts: dict):
    engines = opts.get("engines") or ["yandex", "bing", "tineye"]
    return [
        str(VENV_BIN / "python"),
        str(BASE_DIR / "runners" / "revimg.py"),
        value,
        "--engines",
        ",".join(engines),
    ], None


# --- command builders -------------------------------------------------------
# each returns (cmd_list, cwd_or_None); first element is the exe name to resolve


def _sherlock(value: str, opts: dict):
    # --no-txt: sherlock drops a <username>.txt report into its working
    # directory (the repo root for the service). Results are read from stdout.
    # --local: the site list bundled with the installed version. Without it
    # sherlock downloads the live list from GitHub at the start of every run,
    # so what gets probed is whatever upstream holds at that moment.
    cmd = [
        "sherlock",
        value,
        "--no-txt",
        "--local",
        "--timeout",
        str(int(opts.get("timeout", 10))),
    ]
    for s in opts.get("sites") or []:
        cmd += ["--site", str(s)]
    return cmd, None


def _maigret(value: str, opts: dict):
    cmd = [
        "maigret",
        value,
        "--no-color",
        "--no-progressbar",
        "--no-autoupdate",
        "--no-recursion",
        "--no-extracting",
        "--timeout",
        str(int(opts.get("timeout", 10))),
    ]
    for s in opts.get("sites") or []:
        cmd += ["--site", str(s)]
    return cmd, None


def _phoneinfoga(value: str, opts: dict):
    return ["phoneinfoga", "scan", "-n", value], None


def _split_phone(value: str) -> tuple[str, str]:
    """('+' + country_code, national_number). Uses phonenumbers when installed,
    else a naive +CC split. ignorant's CLI wants them as separate positional args."""
    try:
        import phonenumbers  # optional dep, see requirements.txt

        n = phonenumbers.parse(value, None)
        return f"+{n.country_code}", str(n.national_number)
    except ImportError:
        pass
    v = re.sub(r"[ \-()]", "", value.strip())
    m = re.match(r"^\+(\d{1,3})(\d{4,})$", v)
    if not m:
        raise ValueError("phone must be international format, e.g. +61400000001")
    return f"+{m.group(1)}", m.group(2)


def _ignorant(value: str, opts: dict):
    cc, national = _split_phone(value)
    return ["ignorant", cc, national], None


def _searchphone(value: str, opts: dict):
    script = PUBLIC_REPOS / "osint" / "searchphone" / "search_phone.py"
    py = VENV_BIN / "python"
    cmd = [str(py), str(script), value]
    return cmd, str(script.parent)


# --- registry ---------------------------------------------------------------

TOOLS: dict[str, dict] = {
    "sherlock": {
        "name": "Sherlock",
        "kind": "username",
        "description": "Hunt down social media accounts by username across 400+ sites (sherlock-project).",
        "hint": ".venv/bin/pip install sherlock-project",
        "build": _sherlock,
        "parse": parse_plus_line,
    },
    "maigret": {
        "name": "Maigret",
        "kind": "username",
        "description": "Username → 3000+ sites including dating platforms (Tinder, Badoo, MeetMe, AFF). Powers the Dating tab.",
        "hint": ".venv/bin/pip install maigret",
        "build": _maigret,
        "parse": parse_plus_line,
    },
    "phoneinfoga": {
        "name": "PhoneInfoga",
        "kind": "phone",
        "description": "Phone number intelligence: number formats, country, carrier, reputation + Google-dork search pivots.",
        "hint": "scripts/setup.sh downloads the release binary into backend/bin/",
        "build": _phoneinfoga,
        "parse": None,  # no link 'found' items — structured info via parse_info
        "parse_info": parse_phoneinfoga_info,
    },
    "holehe": {
        "name": "Holehe",
        "kind": "email",
        "description": "Checks if an email is registered on 120+ platforms (Instagram, Adobe, etc.) via password-reset flows.",
        "hint": ".venv/bin/pip install holehe",
        "build": _holehe,
        "parse": lambda line: parse_plus_line(line, require_url=False),
    },
    "revimg": {
        "name": "Image Discovery",
        "kind": "image",
        "description": "Reverse-image online discovery: finds pages where an image (or similar) appears — Yandex/Bing/TinEye. Discovery only; face analysis stays in qalarc's own face-engine stack.",
        "hint": ".venv/bin/pip install PicImageSearch pyquery (plus lxml)",
        "build": _revimg,
        "parse": parse_plus_line,
        # library-runner tool (no console script) — installed = runner + venv python present
        "enabled_check": lambda: (
            (BASE_DIR / "runners" / "revimg.py").is_file()
            and (VENV_BIN / "python").exists()
        ),
    },
    "ignorant": {
        "name": "Ignorant",
        "kind": "phone",
        "description": "Checks whether a phone number is registered on platforms (Snapchat, Instagram…).",
        "hint": ".venv/bin/pip install ignorant",
        "build": _ignorant,
        "parse": lambda line: parse_plus_line(line, require_url=False),
        # Not run unless OSINT_ENABLE_IGNORANT=1 (jobs._run_tool). Verified
        # 2026-12-20 on numbers nobody owns: its Instagram module counts any
        # reply but "No users found" as registered — so every number comes back
        # "registered on instagram.com" — and its Amazon and Snapchat endpoints
        # no longer answer. Last released 2021-03; it also upgrades itself from
        # PyPI on every run when a newer version appears.
        "retired": (
            "reports a number as registered on Instagram whatever Instagram answers "
            "(checked on made-up numbers); its other two site checks no longer work"
        ),
    },
    "searchphone": {
        "name": "SearchPhone",
        "kind": "phone",
        "description": "Multi-API phone OSINT (Google/GitHub/Reddit/DDG + Hudson Rock) with report generation.",
        "hint": "requires SEARCHPHONE_ENABLED=1 + API keys — see public_repos/osint/searchphone/example.env",
        "build": _searchphone,
        "parse": parse_plus_line,
        "enabled_check": lambda: os.environ.get("SEARCHPHONE_ENABLED") == "1",
    },
}


def tool_status() -> list[dict]:
    out = []
    for tid, spec in TOOLS.items():
        retired = spec.get("retired") if os.environ.get(f"OSINT_ENABLE_{tid.upper()}") != "1" else None
        installed = not retired and (
            bool(resolve_exe(tid)) or bool(spec.get("enabled_check") and spec["enabled_check"]())
        )
        row = {
            "id": tid,
            "name": spec["name"],
            "kind": spec["kind"],
            "installed": installed,
            "description": spec["description"],
            "hint": spec["hint"],
        }
        if retired:
            # an installed tool that is not run must not be offered as available
            row["retired"] = retired
            row["hint"] = f"retired — not run; set OSINT_ENABLE_{tid.upper()}=1 to run it anyway"
        out.append(row)
    return out


def tools_installed_count() -> int:
    return sum(1 for t in tool_status() if t["installed"])
