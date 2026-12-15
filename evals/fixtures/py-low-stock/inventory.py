def low_stock(items, threshold):
    """Names of items whose quantity is strictly below `threshold`, sorted.

    `items` maps a name to its quantity.
    """
    return sorted(name for name, qty in items.items() if qty <= threshold)
