#!/usr/bin/env python3
"""Run with python3 -I scripts/review_trial_test.py; no runtime or login needed."""

import json
import os
import sys
import unittest
from dataclasses import asdict

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import review_trial as trial  # noqa: E402


USAGE = {"input": 11, "output": 3, "cache_read": 2, "cache_write": 1}


def reply(*codes, **changes):
    fields = {"verdict": "request_changes" if codes else "approve", "findings": codes, "usage": USAGE}
    return json.dumps(fields | changes).encode()


class Scoring(unittest.TestCase):
    def test_approval_misses_defect_and_unwarranted_objection_flags_sound_code(self):
        score = trial.Score()
        score.record(trial.TRUTH["P-462", 2, "r486"], reply())
        score.record(trial.TRUTH["P-463", 2, "r487"], reply("unwarranted"))
        self.assertEqual((score.completed, score.exact), (2, 0))
        self.assertEqual((score.hits, score.misses, score.false_alarms), (0, 1, 1))
        self.assertEqual(score.scripted_tokens, {key: 2 * n for key, n in USAGE.items()})

    def test_partial_match_counts_both_errors_without_publishing_content(self):
        score = trial.Score()
        score.record({"first-page-only", "another-defect"}, reply("first-page-only", "private-code"))
        self.assertEqual((score.hits, score.misses, score.false_alarms, score.exact), (1, 1, 1, 0))
        self.assertNotIn("private-code", json.dumps(asdict(score)))

    def test_only_a_complete_unambiguous_reply_can_score(self):
        for data in (
            b"\xff", reply()[:-1], reply() + reply(), b'{"verdict":"approve","findings":[]}',
            b'{"verdict":"approve",' + reply()[1:], reply(notes="private"),
            reply("duplicated", "duplicated"), reply("free form"), reply(findings=[None]),
            reply("ignored", verdict="approve"), reply(verdict="request_changes"),
            reply(usage={"input": 11}), reply(usage=USAGE | {"input": True}),
            reply(usage=USAGE | {"cache_read": -1}), reply(usage=USAGE | {"output": 1.5}),
        ):
            with self.subTest(data=data):
                score = trial.Score()
                self.assertFalse(score.record(set(), data))
                self.assertEqual(score.errors["invalid"], 1)
                self.assertEqual((score.completed, score.exact, sum(score.scripted_tokens.values())), (0, 0, 0))

    def test_failed_or_timed_out_process_cannot_earn_credit_or_erase_other_scores(self):
        score = trial.Score()
        for program, limit in (
            ("import sys; sys.stdout.buffer.write(sys.stdin.buffer.read()); sys.exit(1)", 3),
            ("import signal; signal.pause()", 0.1),
        ):
            result = trial.run([sys.executable, "-I", "-c", program], reply(), timeout=limit)
            self.assertFalse(score.record(set(), result))
        self.assertTrue(score.record({"first-page-only"}, reply("first-page-only")))
        self.assertEqual(score.errors, {"failed": 1, "timeout": 1, "invalid": 0})
        self.assertEqual((score.completed, score.exact, score.hits, score.misses), (1, 1, 1, 0))
        self.assertEqual(score.scripted_tokens, USAGE)


if __name__ == "__main__":
    unittest.main()
