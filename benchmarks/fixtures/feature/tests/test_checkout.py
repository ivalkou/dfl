import unittest
from datetime import date

from orders import checkout


class CheckoutTests(unittest.TestCase):
    def setUp(self):
        self.catalog = {
            "SAVE10": {
                "kind": "percent", "value": 10, "min_cents": 500,
                "expires": date(2026, 6, 30), "limit": 3,
            },
            "CREDIT": {
                "kind": "fixed", "value": 250, "min_cents": 0,
                "expires": date(2026, 12, 31), "limit": 1,
            },
        }
        self.uses = {}
        self.options = dict(today=date(2026, 6, 1), catalog=self.catalog, uses=self.uses)

    def test_no_coupon(self):
        self.assertEqual(checkout(725, **self.options), 725)
        self.assertEqual(checkout(0, None, **self.options), 0)
        self.assertEqual(self.uses, {})

    def test_invalid_subtotals(self):
        for amount in [-1, True, 2.5, "125"]:
            with self.subTest(amount=amount), self.assertRaises(ValueError):
                checkout(amount, **self.options)

    def test_unknown_code(self):
        with self.assertRaises(ValueError):
            checkout(850, "UNKNOWN", **self.options)
        self.assertEqual(self.uses, {})

    def test_percentage_coupon(self):
        self.assertEqual(checkout(875, "SAVE10", **self.options), 788)
        self.assertEqual(self.uses, {"SAVE10": 1})

    def test_fixed_coupon(self):
        self.assertEqual(checkout(875, "CREDIT", **self.options), 625)
        self.assertEqual(self.uses, {"CREDIT": 1})
