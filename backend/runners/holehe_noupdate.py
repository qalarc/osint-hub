#!/usr/bin/env python
"""holehe_noupdate.py — holehe without its self-upgrade, for the Qalarc OSINT Hub.

holehe's maincore() calls check_update() before it reads its arguments: it asks
pypi.org for the newest version and, when that differs from the installed one,
runs `pip3 install --upgrade holehe` in the environment that launched it, then
exits without scanning. That is code installed from the network in the middle
of a job, unasked — in this field that is the pattern to refuse, whatever the
package. The installed package is not modified: its main() is run with that one
function replaced. To upgrade deliberately: .venv/bin/pip install --upgrade holehe

Usage:  holehe_noupdate.py <email> [holehe options] — output and exit codes are holehe's own.
Not named holehe.py: launched as a script, this folder is first on its path, and a
file of that name here would shadow the package it loads.
"""

import sys


def main():
    try:
        from holehe import core
    except ImportError as exc:
        print(f"[*] holehe is not installed in this environment: {exc}", flush=True)
        sys.exit(3)
    core.check_update = lambda: None
    sys.argv[0] = "holehe"
    core.main()


if __name__ == "__main__":
    main()
