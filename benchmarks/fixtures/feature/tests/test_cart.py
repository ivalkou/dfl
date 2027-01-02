import unittest

from orders import Cart, Line, Price


class PricingTests(unittest.TestCase):
    def test_best_qualifying_break_sets_the_price_for_every_unit(self):
        price = Price(125, ((5, 110), (12, 95)))
        for count, expected in [(1, 125), (5, 110), (11, 110), (12, 95), (20, 95)]:
            with self.subTest(count=count):
                self.assertEqual(price.unit_price(count), expected)

    def test_invalid_breaks(self):
        for breaks in [((1, 90),), ((3, 110),), ((5, 90), (4, 80)), ((5, -1),)]:
            with self.subTest(breaks=breaks), self.assertRaises(ValueError):
                Price(100, breaks)


class CartTests(unittest.TestCase):
    def setUp(self):
        self.cart = Cart()
        self.prices = {"pad": Price(400), "pen": Price(150, ((3, 120),))}

    def test_additions_combine_before_pricing(self):
        self.cart.add("pen")
        self.cart.add("pad", 2)
        self.cart.add("pen", 2)
        self.assertEqual(
            self.cart.lines(self.prices), (Line("pen", 3, 120), Line("pad", 2, 400))
        )
        self.assertEqual(self.cart.subtotal(self.prices), 1160)

    def test_removal_reprices_without_changing_previous_quote(self):
        self.cart.add("pen", 3)
        quote = self.cart.lines(self.prices)
        self.cart.remove("pen")
        self.assertEqual(self.cart.subtotal(self.prices), 300)
        self.assertEqual(quote[0].total_cents, 360)
        self.cart.remove("pen", 2)
        self.assertEqual(self.cart.subtotal(self.prices), 0)

    def test_invalid_edits_preserve_quantities(self):
        self.cart.add("pad")
        with self.assertRaises(ValueError):
            self.cart.remove("pad", 2)
        with self.assertRaises(ValueError):
            self.cart.add("pad", 0)
        self.assertEqual(self.cart.subtotal(self.prices), 400)

    def test_missing_price_does_not_silently_drop_a_line(self):
        self.cart.add("pad")
        self.cart.add("ink")
        with self.assertRaises(KeyError):
            self.cart.subtotal(self.prices)
