"""Volume pricing for a single SKU. All amounts are integer cents."""

from dataclasses import dataclass


def require_cents(amount: int) -> None:
    if type(amount) is not int or amount < 0:
        raise ValueError("expected a nonnegative amount in cents")


def require_quantity(quantity: int) -> None:
    if type(quantity) is not int or quantity < 1:
        raise ValueError("quantity must be a positive integer")


@dataclass(frozen=True)
class Price:
    """Each break is (minimum quantity, new unit price) in ascending order."""

    unit_cents: int
    breaks: tuple[tuple[int, int], ...] = ()

    def __post_init__(self) -> None:
        require_cents(self.unit_cents)
        last_minimum, last_price = 1, self.unit_cents
        for minimum, cents in self.breaks:
            require_quantity(minimum)
            require_cents(cents)
            if minimum <= last_minimum or cents >= last_price:
                raise ValueError("each break must increase quantity and reduce price")
            last_minimum, last_price = minimum, cents

    def unit_price(self, quantity: int) -> int:
        require_quantity(quantity)
        for minimum, cents in reversed(self.breaks):
            if quantity >= minimum:
                return cents
        return self.unit_cents
