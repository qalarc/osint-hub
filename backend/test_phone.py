"""The hub's own phone tool, and the binary it replaced — `python -m unittest test_phone` (from backend/)."""

from __future__ import annotations

import os
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock
from urllib.parse import unquote_plus

import app
import jobs
import tools

MADE_UP = "+61400000000"  # a number nobody owns
PIVOTS = sum(1 for _ in tools.phone_dorks("61400000000", MADE_UP, "0400000000", "0400 000 000"))


def facts_of(value: str) -> dict:
    _, info = tools.phone_facts(value, {})
    return {i["key"]: i["value"] for i in info if "value" in i}


class PhoneFacts(unittest.TestCase):
    """Read off the digits, offline — and saying no more than the digits say."""

    def test_the_facts_phoneinfoga_returned(self):
        facts = facts_of(MADE_UP)
        self.assertEqual(facts["Raw local"], "0400000000")
        self.assertEqual(facts["Local"], "0400 000 000")
        self.assertEqual(facts["E164"], MADE_UP)
        self.assertEqual(facts["Country"], "AU")
        self.assertEqual(facts["Valid"], "yes")

    def test_line_type_and_the_carrying_range_are_labelled_as_such(self):
        facts = facts_of(MADE_UP)
        self.assertEqual(facts["Line type"], "mobile")
        self.assertIn("range this prefix was assigned to", facts["Carrier"])

    def test_a_landline_says_where_it_is(self):
        facts = facts_of("+442079460958")
        self.assertEqual(facts["Line type"], "fixed line")
        self.assertEqual(facts["Area"], "London")
        self.assertNotIn("Carrier", facts)

    def test_it_matches_nothing(self):
        found, _ = tools.phone_facts(MADE_UP, {})
        self.assertEqual(found, [], "a number's format is not a place it is registered")

    def test_a_number_it_cannot_read_is_an_error_not_a_result(self):
        with self.assertRaises(ValueError):
            tools.phone_facts("0425 228 338", {})  # no country code
        facts = facts_of("+612999")
        self.assertTrue(facts["Valid"].startswith("no"))
        self.assertNotIn("Timezone", facts)
        self.assertNotIn("Country", facts)


class PhonePivots(unittest.TestCase):
    """The Google dorks are what phoneinfoga's scan returned for the same
    number (recorded 2026-12-20): the same 45, in the same order."""

    def test_count_and_first_and_last(self):
        urls = [d["url"] for d in tools.phone_dorks("61400000000", MADE_UP, "0400000000", "0400 000 000")]
        self.assertEqual(len(urls), 45)
        queries = [unquote_plus(u.split("q=", 1)[1]) for u in urls]
        self.assertEqual(queries[0], 'site:facebook.com intext:"61400000000" | intext:"+61400000000" | intext:"0400000000"')
        self.assertEqual(queries[4], 'site:vk.com intext:"61400000000" | intext:"+61400000000" | intext:"0400000000"')
        self.assertEqual(queries[5], 'site:hs3x.com intext:"61400000000"')
        self.assertEqual(queries[39], 'site:pastebin.com intext:"61400000000" | intext:"+61400000000" | intext:"0400000000"')
        self.assertEqual(queries[-1], (
            '(ext:doc | ext:docx | ext:odt | ext:pdf | ext:rtf | ext:sxw | ext:psw | ext:ppt | ext:pptx | '
            'ext:pps | ext:csv | ext:txt | ext:xls) intext:"61400000000" | intext:"+61400000000" | intext:"0400000000"'
        ))
        # encoded the way the binary encoded them: a plus is %2B, a space is +
        self.assertIn("site%3Afacebook.com+intext%3A%2261400000000%22+%7C+intext%3A%22%2B61400000000%22", urls[0])

    def test_every_pivot_names_the_number(self):
        for d in tools.phone_dorks("61400000000", MADE_UP, "0400000000", "0400 000 000"):
            self.assertTrue(d["url"].startswith(tools.GOOGLE_SEARCH))
            self.assertTrue(
                any(form in unquote_plus(d["url"]) for form in ("61400000000", MADE_UP, "0400000000")),
                d["url"],
            )

    def test_only_a_search_engine_is_addressed(self):
        hosts = {d["url"].split("/")[2] for d in tools.phone_dorks("61", "+61", "0", "0")}
        self.assertEqual(hosts, {"www.google.com"})


class RunsInProcess(unittest.TestCase):
    def test_nothing_is_spawned_and_the_events_match_a_scanner(self):
        res = {"tool": "phone", "qtype": "phone", "qvalue": MADE_UP, "status": "running", "found": [], "info": []}
        job = SimpleNamespace(
            options={}, lock=threading.Lock(), emitted=[],
            emit=lambda event, **data: job.emitted.append((event, data)),
        )
        with mock.patch.object(jobs, "resolve_exe", side_effect=AssertionError("nothing may be spawned")), \
                mock.patch.object(jobs.subprocess, "Popen", side_effect=AssertionError("nothing may be spawned")):
            jobs.JobsManager.__new__(jobs.JobsManager)._run_tool(job, res)
        self.assertEqual(res["status"], "done")
        self.assertEqual(res["found"], [])
        self.assertEqual(len(res["info"]), 10 + PIVOTS, "ten facts, then the pivots")
        kinds = [e for e, _ in job.emitted]
        self.assertEqual(kinds.count("log"), 1)
        self.assertEqual(kinds.count("info"), len(res["info"]))
        self.assertNotIn("found", kinds)
        self.assertIn("nothing run", dict(job.emitted[0][1])["line"])


class ReplacesTheBinary(unittest.TestCase):
    """phoneinfoga was a prebuilt executable from a GitHub release. A caller
    that still names it is answered by the hub's own tool; opted back in, the
    binary is asked for and the retired branch refuses it."""

    def test_a_caller_naming_phoneinfoga_gets_phone(self):
        with mock.patch.dict(os.environ, {"OSINT_ENABLE_PHONEINFOGA": ""}):
            self.assertEqual(tools.resolve_tool("phoneinfoga"), "phone")
            job = jobs.Job("phone", MADE_UP, ["phoneinfoga"], {})
            self.assertEqual(job.tools, ["phone"])
            self.assertEqual([r["tool"] for r in job.results], ["phone"])

    def test_the_api_route_resolves_it_too(self):
        captured = {}
        with mock.patch.dict(os.environ, {"OSINT_ENABLE_PHONEINFOGA": ""}), mock.patch.object(
            app.manager,
            "create",
            side_effect=lambda type_, value, tools_, options: (captured.update(tools=tools_), SimpleNamespace(id="j_x"))[1],
        ):
            request = SimpleNamespace(client=SimpleNamespace(host="127.0.0.1"))
            app.scan(
                app.ScanRequest(type="phone", value=MADE_UP, tools=["phoneinfoga", "phone"]),
                request,
                None,
            )
        self.assertEqual(captured["tools"], ["phone"], "once, under the name that runs")

    def test_opted_back_in_the_binary_is_asked_for(self):
        with mock.patch.dict(os.environ, {"OSINT_ENABLE_PHONEINFOGA": "1"}):
            self.assertEqual(tools.resolve_tool("phoneinfoga"), "phoneinfoga")
            job = jobs.Job("phone", MADE_UP, ["phoneinfoga"], {})
            self.assertEqual(job.tools, ["phoneinfoga"])

    def test_neither_offered_nor_downloaded(self):
        with mock.patch.dict(os.environ, {"OSINT_ENABLE_PHONEINFOGA": ""}):
            row = next(t for t in tools.tool_status() if t["id"] == "phoneinfoga")
        self.assertFalse(row["installed"])
        self.assertIn("retired", row)
        self.assertIn("`phone` answers instead", row["hint"])
        setup = (Path(__file__).resolve().parent.parent / "scripts" / "setup.sh").read_text()
        self.assertNotIn("phoneinfoga", setup)
        self.assertNotIn("releases", setup, "setup downloads no release binary")
