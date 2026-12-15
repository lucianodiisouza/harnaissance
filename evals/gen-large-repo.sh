#!/bin/sh
# Writes a deterministic "large repository" into the directory given as $1:
# 400 small Python modules under shop/ plus one module (the receipt total)
# that a task can describe only in words. The same bytes every run, so eval
# results with retrieval on and off are comparable. Used by the
# `large-repo-*` cases in evals/suite.toml (`fixture = ...`).
set -eu

dir=${1:?usage: gen-large-repo.sh <dir>}
mkdir -p "$dir/shop" "$dir/tests"
: >"$dir/shop/__init__.py"
printf 'checks = ["python3 -m unittest discover -s tests"]\nmax_attempts = 2\n' >"$dir/harn.toml"

words="shipping inventory coupon warehouse loyalty refund payout ledger carrier pallet"
n=0
while [ "$n" -lt 400 ]; do
  n=$((n + 1))
  w=$(echo "$words" | cut -d' ' -f$((n % 10 + 1)))
  f=$(printf '%s/shop/mod_%04d.py' "$dir" "$n")
  {
    printf '"""%s helpers, number %d."""\n\n\n' "$w" "$n"
    printf 'def %s_total_%d(amount):\n' "$w" "$n"
    printf '    """Adds the %s fee number %d to an amount in cents."""\n' "$w" "$n"
    printf '    return amount + %d\n\n\n' "$n"
    printf 'def %s_label_%d(name):\n' "$w" "$n"
    printf '    return "%s-%d: " + name\n' "$w" "$n"
  } >"$f"
done

# Every 40th module also mentions tax, so the vocabulary is not unique to the
# one file that matters.
n=0
while [ "$n" -lt 400 ]; do
  n=$((n + 40))
  f=$(printf '%s/shop/mod_%04d.py' "$dir" "$n")
  printf '\n\ndef tax_note_%d():\n    return "tax rules live elsewhere"\n' "$n" >>"$f"
done

# The relevant module: the tax on a subtotal is cut off instead of rounded
# to the nearest cent (halves go up).
cat >"$dir/shop/mod_0237_receipt.py" <<'EOF'
"""What a customer sees at the bottom of a printed receipt."""


def receipt_total(subtotal_cents, tax_bp):
    """Subtotal plus tax, in cents. `tax_bp` is the tax rate in basis points."""
    tax = subtotal_cents * tax_bp // 10000
    return subtotal_cents + tax
EOF

cat >"$dir/tests/test_receipt.py" <<'EOF'
import importlib
import pkgutil
import unittest

import shop


def find(name):
    for info in pkgutil.iter_modules(shop.__path__):
        mod = importlib.import_module("shop." + info.name)
        if hasattr(mod, name):
            return getattr(mod, name)
    raise AssertionError(name + " not found")


class Receipt(unittest.TestCase):
    def test_exact_tax(self):
        self.assertEqual(find("receipt_total")(1000, 1000), 1100)

    def test_half_a_cent_rounds_up(self):
        self.assertEqual(find("receipt_total")(1005, 1000), 1106)

    def test_below_half_rounds_down(self):
        self.assertEqual(find("receipt_total")(1004, 1000), 1104)


if __name__ == "__main__":
    unittest.main()
EOF
