import unittest

from availability import free_slots


class AvailabilityTests(unittest.TestCase):
    def test_booking_already_in_progress(self):
        self.assertEqual(free_slots(60, 120, [(45, 80)], 10), [(80, 120)])

    def test_nested_booking(self):
        busy = [(10, 70), (20, 40)]
        self.assertEqual(free_slots(0, 90, busy, 5), [(0, 10), (70, 90)])

    def test_exact_fit_at_end(self):
        self.assertEqual(free_slots(0, 60, [(0, 45)], 15), [(45, 60)])

    def test_unsorted_bookings_and_short_breaks(self):
        busy = [(80, 90), (25, 30), (10, 20)]
        original = busy.copy()
        self.assertEqual(free_slots(0, 100, busy, 8), [(0, 10), (30, 80), (90, 100)])
        self.assertEqual(busy, original)

    def test_empty_window(self):
        self.assertEqual(free_slots(10, 10, [], 1), [])
