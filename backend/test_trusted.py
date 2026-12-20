"""Who draws on the hub's larger scan budget — `python -m unittest test_trusted` (from backend/)."""

import unittest
from unittest import mock

import app


class TrustedCaller(unittest.TestCase):
    def test_loopback_and_the_token_are_trusted(self):
        with mock.patch.object(app, "AUTH_TOKEN", "hub-secret"):
            self.assertTrue(app.trusted_caller("127.0.0.1", None), "the NEXUS connector on this machine")
            self.assertTrue(app.trusted_caller("203.0.113.9", "Bearer hub-secret"))
            self.assertFalse(app.trusted_caller("203.0.113.9", "Bearer wrong"))
            self.assertFalse(app.trusted_caller("203.0.113.9", None))

    def test_without_a_token_configured_only_loopback_is_trusted(self):
        with mock.patch.object(app, "AUTH_TOKEN", ""):
            self.assertTrue(app.trusted_caller("::1", None))
            self.assertFalse(app.trusted_caller("203.0.113.9", "Bearer "), "a token nobody set vouches for nobody")


class Budgets(unittest.TestCase):
    def test_trusted_callers_are_not_locked_out_by_the_anonymous_budget(self):
        with mock.patch.dict("os.environ", {"OSINT_HUB_RATE_LIMIT": "3/hour", "OSINT_HUB_RATE_LIMIT_TRUSTED": "10/hour"}):
            import jobs

            m = jobs.JobsManager()
            for _ in range(3):
                self.assertTrue(m.rate.allow("127.0.0.1")[0])
            self.assertFalse(m.rate.allow("127.0.0.1")[0], "anonymous bucket is spent")
            self.assertTrue(m.rate_trusted.allow("127.0.0.1")[0], "the trusted bucket is separate")


if __name__ == "__main__":
    unittest.main()
