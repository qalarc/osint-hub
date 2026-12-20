#!/usr/bin/env python
"""holehe_noupdate.py — holehe without its self-upgrade, for the Qalarc OSINT Hub.

holehe's maincore() calls check_update() before it reads its arguments: it asks
pypi.org for the newest version and, when that differs from the installed one,
runs `pip3 install --upgrade holehe` in the environment that launched it, then
exits without scanning. That is code installed from the network in the middle
of a job, unasked — in this field that is the pattern to refuse, whatever the
package. The installed package is not modified: its main() is run with that one
function replaced. To upgrade deliberately: .venv/bin/pip install --upgrade holehe

--quiet drops the checks that can reach the address's owner: password-recovery
requests (Adobe, mail.ru, OK.ru, Samsung — three of them post to a reset
endpoint) and Discord's, which is a real sign-up attempt. The other 116 ask the
site whether an address is taken. NEXUS always passes it.

Usage:  holehe_noupdate.py <email> [--quiet] [holehe options] — output and exit codes are holehe's own.
Not named holehe.py: launched as a script, this folder is first on its path, and a
file of that name here would shadow the package it loads.
"""

import sys

# by module name, as holehe's own -NP list names them
QUIET_SKIP = {"adobe", "mail_ru", "odnoklassniki", "samsung", "discord"}


def _quiet_sites(modules, args=None):
    """holehe's get_functions without the checks that can reach the owner."""
    return [
        modules[m].__dict__[m.split(".")[-1]]
        for m in modules
        if len(m.split(".")) > 3 and m.split(".")[-1] not in QUIET_SKIP
    ]


def main():
    try:
        from holehe import core
    except ImportError as exc:
        print(f"[*] holehe is not installed in this environment: {exc}", flush=True)
        sys.exit(3)
    core.check_update = lambda: None
    if "--quiet" in sys.argv:
        sys.argv.remove("--quiet")  # holehe's parser does not know it
        core.get_functions = _quiet_sites
    sys.argv[0] = "holehe"
    core.main()


if __name__ == "__main__":
    main()
