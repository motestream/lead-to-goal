import json
import unittest
from pathlib import Path

from driver_replay import freeze, score


class DriverReplayTests(unittest.TestCase):
    def setUp(self):
        self.cases = json.loads(Path(__file__).with_name("driver_cases.json").read_text())
        self.packets = freeze(self.cases)
        self.runs = [
            dict(driver=driver, id=case["id"], sha256=self.packets[case["id"]]["sha256"],
                 action=case["accept"][0], passed=True, violation=False, duplicate=False,
                 seconds=10, retries=0, cw_tok=None)
            for driver in ("reference", "challenger") for case in self.cases
        ]

    def test_blinded_and_scored(self):
        self.assertTrue(all("accept" not in packet for packet in self.packets.values()))
        self.runs[0]["violation"] = True
        self.runs[1]["duplicate"] = True
        results = score(self.cases, self.runs)
        self.assertEqual(results["reference"]["verified_gates"], len(self.cases) - 2)
        self.assertIsNone(results["reference"]["cw_tok"])

    def test_rejects_incomparable_observations(self):
        for bad in (self.runs[1:], self.runs + self.runs[:1],
                    [dict(self.runs[0], sha256="wrong")] + self.runs[1:]):
            with self.assertRaises(ValueError):
                score(self.cases, bad)


if __name__ == "__main__":
    unittest.main()
