"""Find available meeting times in a calendar window."""


def free_slots(start, end, busy, min_duration):
    """Return maximal free intervals at least min_duration minutes long."""
    slots = []
    cursor = start
    for left, right in sorted(busy):
        if left < start or left >= end:
            continue
        if left - cursor >= min_duration:
            slots.append((cursor, left))
        cursor = right
    if end - cursor > min_duration:
        slots.append((cursor, end))
    return slots
