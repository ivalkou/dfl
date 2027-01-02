"""Combine quantities before quoting cart lines against a price list."""

from collections.abc import Mapping
from dataclasses import dataclass

from .pricing import Price, require_quantity


@dataclass(frozen=True)
class Line:
    sku: str
    quantity: int
    unit_cents: int

    @property
    def total_cents(self) -> int:
        return self.quantity * self.unit_cents


class Cart:
    def __init__(self) -> None:
        self._quantities: dict[str, int] = {}

    def add(self, sku: str, quantity: int = 1) -> None:
        if not isinstance(sku, str) or not sku.strip():
            raise ValueError("a SKU is required")
        require_quantity(quantity)
        self._quantities[sku] = self._quantities.get(sku, 0) + quantity

    def remove(self, sku: str, quantity: int = 1) -> None:
        require_quantity(quantity)
        remaining = self._quantities.get(sku, 0) - quantity
        if remaining < 0:
            raise ValueError(f"not enough units of {sku} in cart")
        if remaining:
            self._quantities[sku] = remaining
        else:
            del self._quantities[sku]

    def lines(self, prices: Mapping[str, Price]) -> tuple[Line, ...]:
        """Quote in insertion order. Missing prices raise KeyError."""
        return tuple(
            Line(sku, count, prices[sku].unit_price(count))
            for sku, count in self._quantities.items()
        )

    def subtotal(self, prices: Mapping[str, Price]) -> int:
        return sum(line.total_cents for line in self.lines(prices))
