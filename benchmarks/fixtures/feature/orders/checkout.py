"""Calculate the amount to collect for a quoted subtotal."""

import datetime

from .pricing import require_cents


def checkout(
    subtotal_cents: int,
    code: str | None = None,
    *,
    today: datetime.date,
    catalog: dict,
    uses: dict,
) -> int:
    require_cents(subtotal_cents)
    if code is not None:
        raise ValueError("coupon codes are not supported")
    return subtotal_cents
