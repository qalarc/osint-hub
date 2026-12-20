"""Unit tests for the hub's hit ranking and page check — `python -m unittest test_hits` (from backend/)."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import subprocess
import sys
import threading
import unittest
from pathlib import Path
from unittest import mock

import hits
import jobs
import tools


def found(tool: str, url: str, site: str, handle: str = "torvalds") -> dict:
    return {"tool": tool, "qtype": "username", "qvalue": handle, "status": "done",
            "found": [{"site": site, "url": url}], "info": []}


class FakeJob:
    def __init__(self, results):
        self.results = results
        self.lock = threading.Lock()
        self.verify = {"state": "pending"}
        self.hits = hits.build_hits(results, "username")
        self.emitted = []
        self.options = {}

    def emit(self, event, **data):
        self.emitted.append((event, data))


class Merge(unittest.TestCase):
    def test_two_tools_one_profile_merge_and_corroborate(self):
        out = hits.build_hits(
            [found("sherlock", "https://www.github.com/torvalds", "GitHub"),
             found("maigret", "https://github.com/torvalds", "GitHub")],
            "username",
        )
        self.assertEqual(len(out), 1)
        self.assertEqual(out[0]["tools"], ["sherlock", "maigret"])
        self.assertEqual(out[0]["tier"], "verified")
        self.assertEqual(out[0]["platform"], "github.com")

    def test_handle_path_and_at_path_are_one_profile(self):
        out = hits.build_hits(
            [found("sherlock", "https://youtube.com/@torvalds", "YouTube"),
             found("maigret", "https://www.youtube.com/torvalds/about", "YouTube")],
            "username",
        )
        self.assertEqual(len(out), 1)

    def test_soft_404_beats_corroboration(self):
        out = hits.build_hits(
            [found("sherlock", "https://www.tiktok.com/@torvalds", "TikTok"),
             found("maigret", "https://tiktok.com/@torvalds", "TikTok")],
            "username",
        )
        self.assertEqual(out[0]["tier"], "filtered")
        self.assertTrue(out[0]["soft"])

    def test_login_wall_is_weak_even_with_two_tools(self):
        out = hits.build_hits(
            [found("sherlock", "https://www.pinterest.com/torvalds/", "Pinterest"),
             found("maigret", "https://pinterest.com/torvalds", "Pinterest")],
            "username",
        )
        self.assertEqual(out[0]["tier"], "weak")

    def test_single_tool_strict_vs_unknown_host(self):
        out = hits.build_hits(
            [found("sherlock", "https://gitlab.com/torvalds", "GitLab"),
             found("maigret", "https://example-forum.net/torvalds", "Example Forum")],
            "username",
        )
        by_host = {h["host"]: h["tier"] for h in out}
        self.assertEqual(by_host["gitlab.com"], "likely")
        self.assertEqual(by_host["example-forum.net"], "single")

    def test_sorted_by_score_and_keeps_its_subject(self):
        out = hits.build_hits(
            [found("maigret", "https://example-forum.net/torvalds", "Example Forum"),
             found("sherlock", "https://gitlab.com/other", "GitLab", handle="other")],
            "",
        )
        self.assertEqual([h["tier"] for h in out], ["likely", "single"])
        self.assertEqual(out[0]["qvalue"], "other")

    def test_a_tool_that_errored_contributes_nothing(self):
        bad = found("maigret", "https://gitlab.com/torvalds", "GitLab")
        bad["status"] = "error"
        out = hits.build_hits([bad], "username")
        self.assertEqual(out, [])


class SoftWindow(unittest.TestCase):
    def _runs(self, flagged_in: list[int]):
        return [
            {"ts": i, "hosts": {"sherlock": ["soft.example"] if flagged else []}}
            for i, flagged in enumerate(flagged_in)
        ]

    def test_flagged_by_any_of_the_last_four_runs(self):
        with mock.patch.object(hits, "_load_runs", return_value=self._runs([0, 1, 0, 0])):
            self.assertIn("soft.example", hits.soft_hosts())
        self.assertIn("tiktok.com", hits.soft_hosts())  # the seed always applies

    def test_ages_out_only_after_four_clean_runs(self):
        with mock.patch.object(hits, "_load_runs", return_value=self._runs([1, 0, 0, 0, 0])):
            self.assertNotIn("soft.example", hits.soft_hosts())

    def test_a_flagged_host_stays_filtered_through_a_miss(self):
        runs = self._runs([1, 0, 0, 0])
        with mock.patch.object(hits, "_load_runs", return_value=runs):
            out = hits.build_hits([found("sherlock", "https://soft.example/torvalds", "Soft")], "username")
        self.assertEqual(out[0]["tier"], "filtered")


class PageCheck(unittest.TestCase):
    def _check(self, url, handle):
        return self.states[url]

    def test_gone_is_demoted_and_recorded_on_both_lists(self):
        job = FakeJob([found("sherlock", "https://gitlab.com/torvalds", "GitLab"),
                       found("maigret", "https://chess.com/member/torvalds", "Chess")])
        self.assertEqual({h["tier"] for h in job.hits}, {"likely"})
        self.states = {"https://gitlab.com/torvalds": {"state": "gone", "status": 404},
                       "https://chess.com/member/torvalds": {"state": "confirmed", "status": 200, "title": "torvalds"}}
        with mock.patch.object(hits, "check_page", self._check):
            out = hits.verify_hits(job)
        by_host = {h["host"]: h for h in job.hits}
        self.assertEqual((by_host["gitlab.com"]["tier"], by_host["gitlab.com"]["score"]), ("weak", 15))
        self.assertIn("gone", by_host["gitlab.com"]["reason"])
        self.assertEqual(by_host["chess.com"]["check"]["state"], "confirmed")
        # first in rank order now that the dead page dropped
        self.assertEqual(job.hits[0]["host"], "chess.com")
        # the per-tool rows carry the same verdict
        rows = [i for r in job.results for i in r["found"]]
        self.assertEqual({i["site"]: (i["tier"], i["check"]["state"]) for i in rows},
                         {"GitLab": ("weak", "gone"), "Chess": ("likely", "confirmed")})
        self.assertEqual(out, {"state": "done", "checked": 2, "gone": 1, "confirmed": 1})
        self.assertEqual(job.verify["state"], "done")
        self.assertEqual([e for e, _ in job.emitted], ["log", "hits_verified"])
        self.assertIn("1 hit(s) are gone", job.emitted[0][1]["line"])

    def test_soft_hits_and_urls_beyond_the_cap_are_not_fetched(self):
        results = [found("sherlock", f"https://site{i}.org/torvalds", f"Site {i}") for i in range(5)]
        results.append(found("sherlock", "https://www.tiktok.com/@torvalds", "TikTok"))
        job = FakeJob(results)
        self.states = {f"https://site{i}.org/torvalds": {"state": "up", "status": 200} for i in range(5)}
        with mock.patch.object(hits, "check_page", self._check), mock.patch.object(hits, "VERIFY_MAX", 3):
            out = hits.verify_hits(job)
        self.assertEqual(out["checked"], 3)
        self.assertEqual(sum(1 for h in job.hits if h.get("check")), 3)
        self.assertFalse(any(h.get("check") for h in job.hits if h["soft"]))

    def test_an_unfetchable_page_is_a_result_not_a_crash(self):
        job = FakeJob([found("sherlock", "https://gitlab.com/torvalds", "GitLab")])
        self.states = {"https://gitlab.com/torvalds": {"state": "error", "error": "ConnectError"}}
        with mock.patch.object(hits, "check_page", self._check):
            hits.verify_hits(job)
        self.assertEqual(job.hits[0]["check"], {"state": "error", "error": "ConnectError"})
        self.assertEqual(job.hits[0]["tier"], "likely")  # unknown is not gone


class Urls(unittest.TestCase):
    def test_host_of(self):
        self.assertEqual(hits.host_of("https://WWW.GitHub.com:443/x?y#z"), "github.com")
        self.assertEqual(hits.host_of("https://user@host.example/path"), "host.example")
        self.assertEqual(hits.host_of(None), "")

    def test_reg_domain(self):
        self.assertEqual(hits.reg_domain("forums.envato.com"), "envato.com")
        self.assertEqual(hits.reg_domain("something.co.uk"), "something.co.uk")
        self.assertEqual(hits.reg_domain("github.com"), "github.com")



class RetiredTools(unittest.TestCase):
    """A retired tool is neither offered nor run — and never reads as a clean "done".

    `ignorant` reported every number as registered on Instagram (any reply but
    "No users found" counted), verified 2026-12-20 on numbers nobody owns.
    """

    RES = {"tool": "ignorant", "qtype": "phone", "qvalue": "+61400000000", "found": [], "info": []}

    def test_not_offered_and_not_run(self):
        with mock.patch.dict(os.environ, {"OSINT_ENABLE_IGNORANT": ""}):
            row = next(t for t in tools.tool_status() if t["id"] == "ignorant")
            self.assertFalse(row["installed"])
            self.assertIn("retired", row)
            res = dict(self.RES, status="running")
            jobs.JobsManager.__new__(jobs.JobsManager)._run_tool(FakeJob([res]), res)
            self.assertEqual(res["status"], "error")
            self.assertIn("retired", res["error"])
            self.assertEqual(res["found"], [])

    def test_opt_in_reaches_the_normal_path(self):
        with mock.patch.dict(os.environ, {"OSINT_ENABLE_IGNORANT": "1"}):
            row = next(t for t in tools.tool_status() if t["id"] == "ignorant")
            self.assertNotIn("retired", row)
            res = dict(self.RES, status="running")
            with mock.patch.object(jobs, "resolve_exe", return_value=None):
                with self.assertRaises(FileNotFoundError):  # past the retired branch
                    jobs.JobsManager.__new__(jobs.JobsManager)._run_tool(FakeJob([res]), res)


class NoSelfUpdate(unittest.TestCase):
    """A scanner must not install code, or change what it probes, mid-job.

    Read from the installed packages as text (2026-12-20), nothing of theirs run:
    holehe 1.61's maincore() calls check_update() *before* it reads its
    arguments — a GET to pypi.org, then `pip3 install --upgrade holehe` when the
    versions differ, then exit. No flag turns it off, so the hub runs it through
    backend/runners/holehe_noupdate.py. sherlock downloads the live site list
    from GitHub at the start of every run unless told --local; maigret updates
    its list unless told --no-autoupdate.
    """

    def test_holehe_runs_through_the_runner(self):
        cmd, _ = tools.TOOLS["holehe"]["build"]("a@b.co", {})
        self.assertTrue(cmd[0].endswith("/.venv/bin/python"))
        self.assertTrue(cmd[1].endswith("runners/holehe_noupdate.py"))
        self.assertEqual(cmd[2:], ["a@b.co", "--no-color", "--no-clear"])
        self.assertTrue(Path(cmd[1]).is_file())

    def test_the_runner_works_the_way_the_hub_launches_it(self):
        # as a script, under the venv python: a file named holehe.py in runners/
        # passed this file's checks and failed here — it shadowed the package
        cmd, _ = tools.TOOLS["holehe"]["build"]("a@b.co", {})
        if not Path(cmd[0]).exists():
            self.skipTest("no venv python")
        try:
            done = subprocess.run(cmd[:2] + ["--help"], capture_output=True, text=True, timeout=60)
        except FileNotFoundError:
            self.skipTest("venv python missing")
        if "not installed" in done.stdout:
            self.skipTest(done.stdout.strip())
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("--no-color", done.stdout)

    def test_quiet_is_passed_only_when_asked(self):
        cmd, _ = tools.TOOLS["holehe"]["build"]("a@b.co", {"quiet": True})
        self.assertIn("--quiet", cmd)
        cmd, _ = tools.TOOLS["holehe"]["build"]("a@b.co", {})
        self.assertNotIn("--quiet", cmd)

    def test_username_sweepers_probe_a_pinned_site_list(self):
        sherlock, _ = tools.TOOLS["sherlock"]["build"]("torvalds", {})
        maigret, _ = tools.TOOLS["maigret"]["build"]("torvalds", {})
        self.assertIn("--local", sherlock)
        self.assertIn("--no-autoupdate", maigret)

    def test_stock_main_reaches_for_the_network_the_runner_does_not(self):
        sys.path.insert(0, str(tools.BASE_DIR))
        try:
            find = importlib.util.find_spec
            if find("holehe") is None or find("runners.holehe_noupdate") is None:
                self.skipTest("holehe not installed")
            from holehe import core
            from runners import holehe_noupdate as runner
        finally:
            sys.path.remove(str(tools.BASE_DIR))
        import httpx
        import inspect

        # main() is trio.run(maincore); the update call is the first line of maincore
        self.assertIn("check_update()", inspect.getsource(core.maincore))
        stock = core.check_update
        offline = mock.patch.object(httpx, "get", side_effect=AssertionError("reached for pypi.org"))
        try:
            with offline, mock.patch.object(sys, "argv", ["holehe", "--help"]), contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaises(AssertionError):  # its own entry point
                    core.main()
            with offline, mock.patch.object(sys, "argv", ["holehe", "--help"]), contextlib.redirect_stdout(io.StringIO()) as out:
                with self.assertRaises(SystemExit) as stop:  # the hub's runner
                    runner.main()
            self.assertEqual(stop.exception.code, 0)
            self.assertIn("--no-color", out.getvalue())
        finally:
            core.check_update = stock


if __name__ == "__main__":
    unittest.main()
