# Meeting availability

Fix three bugs in `availability.py` only. Keep the public function signature
and use only the Python standard library. Do not edit the tests.

`free_slots(start, end, busy, min_duration)` returns the maximal free intervals
inside the requested window, ordered by start time, as a list of `(start, end)`
tuples. All times are integer minutes. Intervals are half-open: `[start, end)`.
The window may be empty. `min_duration` is positive; a free interval of exactly
that length qualifies.

`busy` is a list of positive-length intervals. They may be unsorted, touch,
overlap, contain one another, or extend outside the window. Only their overlap
with the window matters. Do not modify the input list.

Run the visible tests from the project root:

```sh
python3 -m unittest discover -s tests
```
