#!/usr/bin/env python3
"""Check what play_upload.py sends for in-app update priority; never reads the service account key."""
import contextlib
import io
import unittest

import play_upload


class PlayUploadTest(unittest.TestCase):
    def test_release_defaults_to_priority_zero(self):
        release = play_upload.release_payload("0.3.28", "31", "Notes", 0)
        self.assertEqual({
            "name": "0.3.28",
            "versionCodes": ["31"],
            "status": "completed",
            "releaseNotes": [{"language": "en-US", "text": "Notes"}],
            "inAppUpdatePriority": 0,
        }, release)

    def test_release_carries_priority_five_for_a_breaking_release(self):
        release = play_upload.release_payload(None, "32", "Breaking", 5)
        self.assertEqual("32", release["name"])
        self.assertEqual(5, release["inAppUpdatePriority"])

    def test_option_defaults_to_zero_and_accepts_five(self):
        parser = play_upload.build_parser()
        self.assertEqual(0, parser.parse_args(["status"]).in_app_update_priority)
        args = parser.parse_args(["upload", "bundle.aab", "--track", "alpha", "--name", "0.3.29",
                                  "--notes", "notes.txt", "--in-app-update-priority", "5"])
        self.assertEqual(5, args.in_app_update_priority)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            parser.parse_args(["upload", "bundle.aab", "--in-app-update-priority", "6"])


if __name__ == "__main__":
    unittest.main()
