"""Compare saved populations and measured work through the project API."""

import unittest

from workspace import Client


class Experiments(Client):
    def test_saved_rates_compare_the_denominator_definition_not_its_total(self):
        def selection(name, count, elapsed, denominator):
            row = {
                "completed": count,
                denominator: elapsed,
                "units": {"completed": "units", denominator: "s"},
            }
            record = self.run_op("contribute", request=name, source="metrics", rows=[row])
            saved = self.run_op(
                "save",
                request=f"save-{name}",
                title=name,
                id=record["id"],
                revision=record["revision"],
                query=dict(op="ratio", field="completed", denominator=denominator),
            )
            return [{"selection": saved["id"]}]

        a = selection("A", 8, 2, "elapsed")
        b = selection("B", 15, 3, "elapsed")
        result = self.run_op("compare_saved", a=a, b=b, method={})
        self.assertEqual(result["difference"], 1, result)
        self.assertEqual(result["unit"], "units/s")
        self.assertEqual(result["ratio"], 1.25)
        c = selection("C", 10, 2, "cpu_time")
        other = self.run_op("compare_saved", a=a, b=c, method={})
        self.assertFalse(other["comparable"])
        self.assertIsNone(other["difference"])


if __name__ == "__main__":
    unittest.main()
