import unittest

from evaluate import summarize


def case(label, *verdicts):
    return {"label": label, "trials": [
        {"verdict": verdict, "required_outcomes": {"R1": verdict}, "run_command_ms": 10.0,
         "source_sha256": "source", "plan_sha256": "policy", "runtime_identity": "runner"}
        for verdict in verdicts
    ]}


class SummaryTests(unittest.TestCase):
    def test_abstentions_are_not_misclassifications_or_coverage(self):
        summary = summarize([case("defective", "failed", "passed", "blocked"),
                             case("correct", "failed", "inconclusive")])
        self.assertEqual(summary["defect_detection"]["rate"], 1 / 3)
        self.assertEqual(summary["false_acceptance"]["rate"], 1 / 3)
        self.assertEqual(summary["false_rejection"]["rate"], 1 / 2)
        self.assertEqual(summary["abstention"]["rate"], 2 / 5)
        self.assertEqual(summary["required_criterion_coverage"]["rate"], 3 / 5)
        self.assertEqual(summary["flaky_cases"]["rate"], 1)
        self.assertEqual(summary["cases_with_matching_input_identities"]["rate"], 1)

    def test_empty_denominator_is_unknown(self):
        summary = summarize([case("correct", "passed")])
        self.assertIsNone(summary["false_acceptance"]["rate"])
        self.assertIsNone(summary["flaky_cases"]["rate"])

    def test_flakiness_captures_criterion_outcomes_even_when_verdict_agrees(self):
        changing = case("defective", "failed", "failed")
        changing["trials"][0]["required_outcomes"]["R2"] = "passed"
        changing["trials"][1]["required_outcomes"]["R2"] = "blocked"
        summary = summarize([changing, case("correct", "passed", "passed")])
        self.assertEqual(summary["flaky_cases"]["rate"], 1 / 2)
