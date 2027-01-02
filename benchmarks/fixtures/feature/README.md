# Order checkout: redeem one coupon

Add coupon support to `orders.checkout` using only the Python standard library
(Python 3.10+). Edit only `orders/*.py`. You may also create `tests/test_new.py`
for additional tests. Do not edit the existing tests or other files.

Keep the public API, including `Cart`, `Line`, `Price` and this signature:

```python
orders.checkout(subtotal_cents: int, code: str | None = None, *,
                today: datetime.date, catalog: dict, uses: dict) -> int
```

The subtotal already includes cart volume pricing. Return the final amount to
pay in integer cents. Preserve existing cart and pricing behavior.

- `subtotal_cents` must be a nonnegative integer (not a boolean). Otherwise
  raise `ValueError`, even when no coupon is supplied.
- An omitted code or `None` means no coupon: return the subtotal unchanged
  without recording a redemption. Accept only one code; no stacking.
- `catalog` maps exact, case-sensitive code strings to dictionaries. Do not
  trim or normalize codes. Each entry has these keys:

  | Key | Meaning |
  | --- | --- |
  | `kind` | `"percent"` or `"fixed"` |
  | `value` | Positive integer: percentage up to 100, or fixed cents |
  | `min_cents` | Nonnegative minimum subtotal in cents, inclusive |
  | `expires` | Last valid `datetime.date`, inclusive; compare with `today` |
  | `limit` | Positive integer maximum number of redemptions |

- `uses` maps codes to nonnegative integer redemption counts. A missing count
  is zero. Assume the catalog entries, counts and supplied date are well formed.
- Raise `ValueError` for an unknown code, any non-string code other than `None`
  (including a list), an expired code, a subtotal below the minimum, or a
  count at or above the limit. Leave all inputs unchanged on failure.
- For a percentage, round the **discount** down to whole cents. For a fixed
  coupon, subtract its value in cents. The payable amount cannot be negative.
- On successful redemption, increment only that code's count in `uses` exactly
  once, even if the discount rounds to zero or the payable amount is zero.
  Never modify `catalog` or its entries.

Run the visible tests from this directory:

```sh
python3 -m unittest discover -s tests
```
