def summarize(path):
    """Reads a CSV with the header `category,amount` and returns a dict that
    maps each category to the sum of its amounts (floats), rounded to 2
    decimals. Blank lines are skipped. A row whose amount is not a number
    raises ValueError naming the line number (1-based, header is line 1)."""
    raise NotImplementedError
